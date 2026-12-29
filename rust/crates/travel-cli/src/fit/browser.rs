//! The shared Chrome, driven through gwebcdb's own commands, and what counts as a loaded
//! price page. Used by `fit read` and `fit options`.

use crate::db;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Instant;

const POLL_SECS: u64 = 3;
/// One browser command; gwebcdb's own page load gives up after 30 s.
const COMMAND_TIMEOUT_SECS: u64 = 60;
/// A page with less text than this after the full wait is a wall or an empty shell.
pub const EMPTY_PAGE_CHARS: usize = 200;
const CAPTURE_GAP: std::time::Duration = std::time::Duration::from_millis(1100);
/// What the agencies show while prices are still coming (StarTravel, Settour).
pub const LOADING_TEXTS: &[&str] = &["資料讀取中", "正在努力查詢"];
/// Pages an agency redirects to while it sells nothing: path, reason.
pub const MAINTENANCE_PAGES: &[(&str, &str)] = &[(
    "/flightsFinishing",
    "Settour updates its flight prices daily 23:30-24:00 Taipei time and sells nothing then; run again after 00:00",
)];

/// How a page ended up after waiting for its prices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    Ready,
    NotReady { why: String, chars: usize },
    Maintenance(&'static str),
}

/// The shared Chrome through gwebcdb's own commands, in a tab of our own.
pub struct Browser {
    /// A tab per run, so a caller's other tabs are never read by mistake.
    agent: String,
    tab: usize,
    opened: bool,
    last_capture: Option<Instant>,
    turso: (String, String),
}

/// Answers a page's own `alert`/`confirm` before it opens: an open one stops the page, and
/// every command that talks to it (Lion warns about an overnight flight 3 s into loading).
/// `confirm` is declined. Runs with every script, because each page load brings them back.
pub const NO_DIALOGS: &str = "window.__fitNotices=window.__fitNotices||[];\
    window.alert=m=>{window.__fitNotices.push(String(m))};\
    window.confirm=m=>{window.__fitNotices.push(String(m));return false};";

/// Page state marker: set on a page once it is done with, gone when the next one loads.
const MARK_DONE: &str = "(()=>{window.__travelFitDone=1;return 'marked'})()";

impl Browser {
    pub fn new() -> Result<Self, String> {
        let caller = std::env::var("GWEBCDB_AGENT_ID").unwrap_or_default();
        let caller = if caller.is_empty() { "travel" } else { &caller };
        Ok(Browser {
            agent: format!("{caller}-fit{}", std::process::id()),
            tab: 0,
            opened: false,
            last_capture: None,
            turso: db::write_credential()?,
        })
    }

    fn command(&self, bin: &str, args: &[&str]) -> Result<String, CommandError> {
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .env("GWEBCDB_AGENT_ID", format!("{}-{}", self.agent, self.tab))
            .env("TURSO_URL", &self.turso.0)
            .env("TURSO_TOKEN", &self.turso.1);
        run_command(cmd, bin, COMMAND_TIMEOUT_SECS)
    }

    /// Open `url` and poll until `ready_text` and a price amount show and nothing says it is
    /// still loading.
    pub fn open_and_wait(&mut self, url: &str, ready_text: &str, wait: i64) -> Result<Opened, String> {
        if self.opened {
            // Without the mark a failed load would leave the previous agency's page to be
            // read as this one's.
            if let Err(e) = self.command("gwebcdb-bridge", &["eval", MARK_DONE]) {
                self.abandon_tab();
                eprintln!("note: the previous page stopped responding ({}); using a new tab", e.text);
            }
        }
        let started = Instant::now();
        let nav = self.command("gwebcdb-bridge", &["navigate", url]);
        // A slow page "times out" here and still finishes loading, so keep the message
        // and let the page itself decide.
        let nav_error = match nav {
            Ok(_) => None,
            Err(e) if e.no_reply => {
                self.abandon_tab();
                return Err(e.text);
            }
            Err(e) => Some(e.text),
        };
        self.opened = true;
        // At once, before the page gets to open one; the probe repeats it if this is too early.
        let _ = self.command("gwebcdb-bridge", &["eval", &format!("(()=>{{{NO_DIALOGS}return 'quiet'}})()")]);

        let probe = ready_probe(ready_text);
        let mut last = (Probe::Waiting, 0);
        loop {
            match self.command("gwebcdb-bridge", &["eval", &probe]) {
                Ok(out) => match parse_probe(&out) {
                    Some((Probe::Ready, _)) => return Ok(Opened::Ready),
                    Some((Probe::Maintenance(i), _)) => {
                        return Ok(Opened::Maintenance(MAINTENANCE_PAGES[i].1));
                    }
                    Some(state) => last = state,
                    None => {}
                },
                Err(e) if e.no_reply => {
                    self.abandon_tab();
                    return Err(format!("the page stopped responding: {}", e.text));
                }
                Err(e) => {
                    if let Some(nav) = &nav_error {
                        return Err(format!("{nav}; {}", e.text));
                    }
                    // Mid-load the page can refuse one evaluation; the wait limit ends this.
                    eprintln!("note: {}", e.text);
                }
            }
            if started.elapsed().as_secs() >= wait as u64 {
                let (state, chars) = last;
                let why = match state {
                    Probe::Loading => format!("the page still says it is loading after {wait}s"),
                    Probe::NoPrice => format!("no price amount on the page after {wait}s"),
                    _ => format!("\"{ready_text}\" did not appear in {wait}s"),
                };
                return match nav_error {
                    Some(nav) if chars < EMPTY_PAGE_CHARS => Err(nav),
                    _ => Ok(Opened::NotReady { why, chars }),
                };
            }
            std::thread::sleep(std::time::Duration::from_secs(POLL_SECS));
        }
    }

    /// Run JS in our tab and return what it printed.
    pub fn eval(&mut self, js: &str) -> Result<String, String> {
        // The default output limit cuts long lists.
        self.command("gwebcdb-bridge", &["eval", js, "--limit", "2000000"]).map_err(|e| {
            if e.no_reply {
                self.abandon_tab();
            }
            e.text
        })
    }

    /// Store the page's text in Turso `captures`; returns the capture id.
    pub fn capture(&mut self, source_id: &str) -> Result<String, String> {
        // gwebcdb names a capture by agency and second and overwrites a repeated name, so
        // two quick pages of one agency must not land in the same second.
        if let Some(rest) = self.last_capture.and_then(|t| CAPTURE_GAP.checked_sub(t.elapsed())) {
            std::thread::sleep(rest);
        }
        let out = match self.command("gwebcdb-ota", &["capture", "--source", source_id]) {
            Ok(out) => out,
            Err(e) => {
                if e.no_reply {
                    self.abandon_tab();
                }
                return Err(e.text);
            }
        };
        self.last_capture = Some(Instant::now());
        out.lines()
            .find_map(|l| l.strip_prefix("capture_id\t"))
            .map(|id| id.trim().to_string())
            .ok_or_else(|| format!("gwebcdb-ota capture printed no capture_id: {}", out.trim()))
    }

    /// Leave a tab that stopped answering open (closing one can take Chrome down with
    /// it, gwebcdb CLAUDE.md) and continue under a new tab identity.
    fn abandon_tab(&mut self) {
        let _ = self.command("gwebcdb-registry", &["release", "--keep-open"]);
        self.tab += 1;
        self.opened = false;
    }

    pub fn release(self) {
        if self.opened {
            if let Err(e) = self.command("gwebcdb-registry", &["release"]) {
                eprintln!("note: the browser tab was not closed: {}", e.text);
            }
        }
    }
}

struct CommandError {
    text: String,
    /// The command was killed after its time limit.
    no_reply: bool,
}

/// Run to completion or kill after `limit` seconds: an agency page can hang the tab, and
/// with it every command that talks to it.
fn run_command(mut cmd: Command, name: &str, limit: u64) -> Result<String, CommandError> {
    let fail = |text: String| CommandError { text, no_reply: false };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(format!("failed to run {name}: {e}")))?;
    // Read on threads so a full pipe cannot stall the child.
    let drain = |stream: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut s) = stream {
                let _ = s.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed().as_secs() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CommandError {
                    text: format!("{name} gave no answer in {limit}s"),
                    no_reply: true,
                });
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => return Err(fail(format!("{name}: {e}"))),
        }
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if status.success() {
        return Ok(out);
    }
    let reason = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no message");
    Err(fail(format!("{name} failed: {}", reason.trim())))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    Ready,
    /// The ready text is not there.
    Waiting,
    /// It is, but so is a loading text.
    Loading,
    /// It is, but no amount of money is.
    NoPrice,
    /// Index into `MAINTENANCE_PAGES`.
    Maintenance(usize),
}

/// `text` as a single-quoted JS string.
pub fn js_str(text: &str) -> String {
    let escaped: String = text
        .chars()
        .flat_map(|c| match c {
            '\\' | '\'' => vec!['\\', c],
            '\n' => vec!['\\', 'n'],
            _ => vec![c],
        })
        .collect();
    format!("'{escaped}'")
}

/// JS array of strings.
pub fn js_list(items: &[&str]) -> String {
    format!("[{}]", items.iter().map(|s| js_str(s)).collect::<Vec<_>>().join(","))
}

/// JS that prints the page's `Probe` state and its text length, ignoring whitespace: a
/// price is often split over lines. The previous page (still marked) and Chrome's own
/// error page count as empty. The length is capped because gwebcdb masks long numbers.
fn ready_probe(ready_text: &str) -> String {
    let wanted: String = ready_text.chars().filter(|c| !c.is_whitespace()).collect();
    let paths: Vec<&str> = MAINTENANCE_PAGES.iter().map(|(p, _)| *p).collect();
    format!(
        "(()=>{{{NO_DIALOGS}const live=document.body&&!window.__travelFitDone&&location.protocol!=='chrome-error:';\
         const t=(live?document.body.innerText:'').replace(/\\s+/g,'');const n=' '+Math.min(t.length,999);\
         const m=live?{}.findIndex(p=>location.pathname.includes(p)):-1;if(m>=0)return 'maintenance '+m;\
         if(!t.includes({}))return 'waiting'+n;\
         if({}.some(l=>t.includes(l)))return 'loading'+n;\
         return /(\\$|TWD|NTD|總金額|總價|售價)[+-]?\\d{{1,3}}(,\\d{{3}})+|\\d{{1,3}}(,\\d{{3}})+元/.test(t)?'ready'+n:'noprice'+n}})()",
        js_list(&paths),
        js_str(&wanted),
        js_list(LOADING_TEXTS),
    )
}

fn parse_probe(out: &str) -> Option<(Probe, usize)> {
    out.lines().rev().find_map(|line| {
        let (word, n) = line.trim().split_once(' ')?;
        let n: usize = n.parse().ok()?;
        match word {
            "ready" => Some((Probe::Ready, n)),
            "waiting" => Some((Probe::Waiting, n)),
            "loading" => Some((Probe::Loading, n)),
            "noprice" => Some((Probe::NoPrice, n)),
            "maintenance" if n < MAINTENANCE_PAGES.len() => Some((Probe::Maintenance(n), 0)),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_ignores_whitespace_and_escapes_the_ready_text() {
        assert!(ready_probe("每人 含稅$").contains("t.includes('每人含稅$')"));
        assert!(ready_probe("it's").contains(r"t.includes('it\'s')"));
    }

    #[test]
    fn every_probe_silences_the_page_dialogs() {
        assert!(ready_probe("總價").starts_with("(()=>{window.__fitNotices="));
        assert!(!NO_DIALOGS.contains('\n') && NO_DIALOGS.ends_with(';'));
    }

    #[test]
    fn probe_states_are_read_back() {
        assert_eq!(parse_probe("attaching to 5 tabs…\nready 999\n"), Some((Probe::Ready, 999)));
        assert_eq!(parse_probe("loading 262\n"), Some((Probe::Loading, 262)));
        assert_eq!(parse_probe("noprice 262\n"), Some((Probe::NoPrice, 262)));
        assert_eq!(parse_probe("maintenance 0\n"), Some((Probe::Maintenance(0), 0)));
        assert_eq!(parse_probe("maintenance 7\n"), None);
        assert_eq!(parse_probe("undefined\n"), None);
    }

    #[test]
    fn a_hanging_command_is_killed() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let started = Instant::now();
        let err = run_command(cmd, "sleep", 1).err().expect("must time out");
        assert!(err.no_reply);
        assert!(started.elapsed().as_secs() < 10);
    }
}
