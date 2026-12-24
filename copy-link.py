#!/usr/bin/python3 -I
"""Copy Encore's Apple Music or Spotify sign-in from another of your computers.

    ./copy-link.py HOST [apple|spotify]

HOST is where you are signed in, reached with ssh. Close Encore on this computer
first. The other one is only read, and can keep playing. The sign-in goes straight
from one browser to the other through ssh: it is never shown or written to a file.
"""
import json, os, shutil, signal, subprocess, sys, tempfile, time
from pathlib import Path

SITES = {"apple": ("apple.com", "https://music.apple.com", "!!window.MusicKit?.getInstance?.()?.isAuthorized"),
         "spotify": ("spotify.com", "https://open.spotify.com", "document.cookie.includes('sp_key') || !!document.querySelector('[data-testid=user-widget-link]')")}
NAMES = ["google-chrome", "google-chrome-stable", "brave-browser", "microsoft-edge", "vivaldi", "chromium"]
DATA = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "encore"


class Browser:
    """The same hidden browser Encore uses, spoken to over a private pipe."""

    def __init__(self, profile):
        exe = next(filter(None, map(shutil.which, NAMES)), None) or sys.exit("No Chrome, Brave, Edge or Vivaldi found.")
        to_read, self.w = os.pipe()
        self.r, from_write = os.pipe()

        def fds():
            a, b = os.dup(to_read), os.dup(from_write)
            while min(a, b) < 5:
                a, b = os.dup(a), os.dup(b)
            os.dup2(a, 3)
            os.dup2(b, 4)

        env = dict(os.environ)
        # ssh does not say so, but the keyring that opens the cookies is the desktop's.
        env.setdefault("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        env.setdefault("DBUS_SESSION_BUS_ADDRESS", f"unix:path={env['XDG_RUNTIME_DIR']}/bus")
        store = ["--password-store=gnome-libsecret"] if gnome() else []
        self.p = subprocess.Popen([exe, "--remote-debugging-pipe", f"--user-data-dir={profile}", "--no-first-run",
                                   "--no-default-browser-check", "--headless=new", *store, "about:blank"], env=env,
                                  stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                  close_fds=False, preexec_fn=fds)
        os.close(to_read), os.close(from_write)
        self.n, self.buf = 0, b""

    def call(self, method, session=None, **params):
        self.n += 1
        m = {"id": self.n, "method": method, "params": params} | ({"sessionId": session} if session else {})
        self.write(json.dumps(m).encode() + b"\0")
        while True:
            while b"\0" not in self.buf:
                got = os.read(self.r, 1 << 16)
                if not got:
                    sys.exit("The browser closed unexpectedly.")
                self.buf += got
            line, self.buf = self.buf.split(b"\0", 1)
            a = json.loads(line)
            if a.get("id") == self.n:
                if "error" in a:
                    sys.exit(f"{method}: {a['error'].get('message')}")
                return a["result"]

    def write(self, data):
        while data:
            data = data[os.write(self.w, data):]

    def page(self, url):
        target = self.call("Target.createTarget", url="about:blank")["targetId"]
        s = self.call("Target.attachToTarget", targetId=target, flatten=True)["sessionId"]
        self.call("Page.navigate", s, url=url)
        return s

    def run(self, s, code):
        return self.call("Runtime.evaluate", s, expression=code, returnByValue=True)["result"].get("value")

    def close(self):
        self.call("Browser.close")
        self.p.wait(15)


def gnome():
    return "GNOME" in os.environ.get("XDG_CURRENT_DESKTOP", "") or subprocess.run(["pgrep", "-xu", str(os.getuid()), "gnome-shell"], stdout=subprocess.DEVNULL).returncode == 0


def wait(b, s, code, seconds):
    end = time.time() + seconds
    while time.time() < end:
        if b.run(s, code):
            return True
        time.sleep(0.4)
    return False


def give(service):
    """On the computer that is signed in: works on a copy, so Encore there is not disturbed."""
    site, home, _ = SITES[service]
    old = DATA / "linked"
    if not (old / "Default").is_dir():
        sys.exit("No account is linked there.")
    with tempfile.TemporaryDirectory(prefix="encore-link-", dir=os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}") as d:
        os.makedirs(f"{d}/Default")
        for name in ["Local State", "Default/Cookies", "Default/Cookies-journal", "Default/Preferences", "Default/Local Storage"]:
            if (old / name).is_dir():
                shutil.copytree(old / name, f"{d}/{name}", ignore=shutil.ignore_patterns("LOCK"))
            elif (old / name).exists():
                shutil.copy2(old / name, f"{d}/{name}")
        b = Browser(d)
        cookies = [c for c in b.call("Storage.getCookies")["cookies"] if ("." + c["domain"].lstrip(".")).endswith("." + site)]
        # A page of the site that runs none of its code.
        s = b.page(home + "/robots.txt")
        wait(b, s, f"location.origin === '{home}' && document.readyState === 'complete'", 20) or sys.exit(f"{home} did not open there.")
        kept = b.run(s, "JSON.stringify(Object.entries(localStorage))")
        b.close()
    json.dump({"cookies": cookies, "kept": json.loads(kept or "[]")}, sys.stdout)


def take(service, got):
    site, home, signed = SITES[service]
    keep = ["name", "value", "domain", "path", "secure", "httpOnly", "sameSite", "priority", "sourceScheme", "sourcePort", "partitionKey"]
    cookies = [{k: c[k] for k in keep if k in c} | ({"expires": c["expires"]} if c.get("expires", -1) > 0 else {}) for c in got["cookies"]]
    (DATA / "linked").mkdir(mode=0o700, parents=True, exist_ok=True)
    b = Browser(DATA / "linked")
    b.call("Storage.setCookies", cookies=cookies)
    s = b.page(home + "/robots.txt")
    wait(b, s, f"location.origin === '{home}' && document.readyState === 'complete'", 20) or sys.exit(f"{home} did not open.")
    b.run(s, f"for (const [k, v] of {json.dumps(got['kept'])}) localStorage.setItem(k, v)")
    b.call("Page.navigate", s, url=home)
    ok = wait(b, s, signed, 40)
    b.close()
    if not ok:
        sys.exit("Copied, but the service did not accept it. Sign in under Settings instead.")
    file = DATA / "linked.json"
    saved = json.loads(file.read_text()) if file.exists() else {}
    saved.setdefault(service, {}).update(linked=True, signed_out=False, synced=0)
    tmp = file.with_suffix(".tmp")
    tmp.write_text(json.dumps(saved))
    tmp.replace(file)


def main():
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    args = sys.argv[1:]
    if args[:1] == ["--give"]:
        return give(args[1])
    service = args[1] if len(args) > 1 else "apple"
    if not args or args[0].startswith("-") or service not in SITES:
        sys.exit(__doc__)
    if subprocess.run(["pgrep", "-xu", str(os.getuid()), "encore"], stdout=subprocess.DEVNULL).returncode == 0:
        sys.exit("Close Encore on this computer first.")
    r = subprocess.run(["ssh", args[0], "python3", "-I", "-", "--give", service], input=Path(__file__).read_bytes(), stdout=subprocess.PIPE)
    if r.returncode or not r.stdout:
        sys.exit("Nothing was changed here.")
    got = json.loads(r.stdout)
    if not got["cookies"]:
        sys.exit(f"{args[0]} is not signed in. Nothing was changed here.")
    take(service, got)
    print("Signed in. Open Encore.")


main()
