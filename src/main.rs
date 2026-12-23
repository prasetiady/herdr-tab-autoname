//! Name herdr TUI tabs after the coding agent's live terminal title.
//!
//! herdr-app shows an agent's terminal title (for example the Claude Code chat
//! summary) on a tab that nobody named. The herdr TUI shows only the tab's
//! position. This program keeps one connection to the herdr server socket and
//! sleeps until herdr reports a change: a terminal title, or a tab that is
//! created, closed, moved, or renamed. Then it reads a snapshot and renames
//! tabs. A name that a person gave a tab is never changed: a tab is renamed
//! only while its label is a number (herdr's default label is the tab's
//! position), the name of a folder that one of its panes is in, or the label
//! this program set last time (kept in a state file).
//! Shell hooks such as Omarchy's name each tab after its folder, so a folder
//! name counts as automatic. When the agent exits, the tab gets back the label
//! it had before the program renamed it.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use std::{env, fs, thread};

const MAX_LEN: usize = 24;
/// How many earlier labels to remember for each tab.
const MAX_PREVIOUS: usize = 8;
/// How long to wait for more events after one, so that a burst gives one pass.
const SETTLE: Duration = Duration::from_millis(250);
/// Time between connection attempts while no herdr server answers.
const RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// Wait before the first reconnect after the server closes the connection.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(2);

/// The herdr socket protocol this program was built and tested against.
const SUPPORTED_PROTOCOL: u64 = 22;
const UPDATE_COMMAND: &str = "curl -fsSL https://raw.githubusercontent.com/prasetiady/herdr-tab-autoname/main/install.sh | sh";

/// herdr events that can change which tabs need a new name. A `pane_updated`
/// event counts only when the pane's title changed.
const SUBSCRIPTIONS: &[&str] = &[
    "pane.updated",
    "pane.agent_detected",
    "pane.closed",
    "tab.created",
    "tab.closed",
    "tab.moved",
    "tab.renamed",
];

/// Prefixes that an agent puts before the useful part of its title.
const TITLE_PREFIXES: &[&str] = &["OC |"];

/// Titles that name the agent program rather than the work.
const GENERIC_TITLES: &[&str] = &["claude", "claude code", "opencode", "codex", "gemini", "terminal"];

/// A tab that this program renamed.
#[derive(Clone, Debug, PartialEq)]
struct Owned {
    /// The label this program set last, or None after it gave the old label back.
    label: Option<String>,
    /// Labels this program set before that, oldest first. herdr saves its
    /// session some seconds after a rename, so a crash can bring one back.
    previous: Vec<String>,
    /// The label to give back when the agent exits: a folder name that a shell
    /// hook set, or None for herdr's default (the tab's position).
    original: Option<String>,
}

impl Owned {
    /// This record after the program sets `label`, or gives the old label back (None).
    fn relabel(self, label: Option<&str>) -> Owned {
        let mut previous = self.previous;
        previous.extend(self.label);
        previous.retain(|p| Some(p.as_str()) != label);
        previous.drain(..previous.len().saturating_sub(MAX_PREVIOUS));
        Owned { label: label.map(str::to_string), previous, original: self.original }
    }
}

/// Tab id to what this program knows about each tab it renamed.
type State = BTreeMap<String, Owned>;

#[derive(Debug, PartialEq)]
struct Tab {
    tab_id: String,
    /// 1-based position in its workspace. An unnamed tab shows this as its label.
    position: usize,
    label: String,
    /// Names of the folders that the tab's panes are in. A shell hook can set
    /// one of these as the label, so they count as automatic labels.
    folders: Vec<String>,
    agent: Option<String>,
    title: Option<String>,
}

#[derive(Debug, PartialEq)]
struct Rename {
    tab_id: String,
    old: String,
    new: String,
}

/// Characters that change how text around them displays without showing
/// themselves: direction overrides and isolates, and zero-width characters.
/// A title could use them to make a tab name read as something else.
fn is_hidden_format_char(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// Return the tab label for an agent title, or None when the title is not useful.
fn label_from_title(title: &str, agent: &str) -> Option<String> {
    let visible: String = title
        .chars()
        .filter(|c| !is_hidden_format_char(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut text = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    for prefix in TITLE_PREFIXES {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim().to_string();
        }
    }
    // Skip a path (a shell's working folder) and a user@host prompt.
    if text.is_empty() || text.starts_with(['~', '/']) || text.contains('@') {
        return None;
    }
    let lower = text.to_lowercase();
    if GENERIC_TITLES.contains(&lower.as_str()) || lower == agent.to_lowercase() {
        return None;
    }
    if text.chars().count() > MAX_LEN {
        let cut: String = text.chars().take(MAX_LEN - 1).collect();
        return Some(format!("{}…", cut.trim_end()));
    }
    Some(text)
}

fn pane_number(pane_id: &str) -> u64 {
    pane_id
        .rsplit_once(":p")
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(u64::MAX)
}

/// The last part of a path, as a shell hook names a tab: `/` for the root.
fn folder_name(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned());
    Some(name.unwrap_or_else(|| "/".to_string()))
}

fn str_field<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn array<'a>(object: &'a Value, key: &str) -> &'a [Value] {
    object.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// Flatten a snapshot into one Tab per tab, with the agent title that names it.
fn tabs_from_snapshot(snapshot: &Value) -> Result<Vec<Tab>, String> {
    let focused: HashMap<&str, &str> = array(snapshot, "layouts")
        .iter()
        .filter_map(|l| Some((str_field(l, "tab_id")?, str_field(l, "focused_pane_id")?)))
        .collect();
    let mut agents_by_tab: HashMap<&str, Vec<&Value>> = HashMap::new();
    for agent in array(snapshot, "agents") {
        if let Some(tab_id) = str_field(agent, "tab_id") {
            agents_by_tab.entry(tab_id).or_default().push(agent);
        }
    }
    let mut folders_by_tab: HashMap<&str, Vec<String>> = HashMap::new();
    for pane in array(snapshot, "panes") {
        let Some(tab_id) = str_field(pane, "tab_id") else { continue };
        let folders = folders_by_tab.entry(tab_id).or_default();
        for key in ["cwd", "foreground_cwd"] {
            if let Some(name) = str_field(pane, key).and_then(folder_name) {
                if !folders.contains(&name) {
                    folders.push(name);
                }
            }
        }
    }
    let mut positions: HashMap<&str, usize> = HashMap::new();
    let mut tabs = Vec::new();
    for tab in array(snapshot, "tabs") {
        let field = |key| str_field(tab, key).ok_or_else(|| format!("snapshot tab has no {key}"));
        let (workspace_id, tab_id, label) = (field("workspace_id")?, field("tab_id")?, field("label")?);
        // The snapshot lists each workspace's tabs in display order.
        let position = positions.entry(workspace_id).or_insert(0);
        *position += 1;
        let agents = agents_by_tab.get(tab_id).map(Vec::as_slice).unwrap_or(&[]);
        let lead = agents
            .iter()
            .find(|a| str_field(a, "pane_id").is_some() && str_field(a, "pane_id") == focused.get(tab_id).copied())
            .or_else(|| agents.iter().min_by_key(|a| pane_number(str_field(a, "pane_id").unwrap_or(""))));
        tabs.push(Tab {
            tab_id: tab_id.to_string(),
            position: *position,
            label: label.to_string(),
            folders: folders_by_tab.remove(tab_id).unwrap_or_default(),
            agent: lead.and_then(|a| str_field(a, "agent")).map(str::to_string),
            title: lead.and_then(|a| str_field(a, "terminal_title_stripped")).map(str::to_string),
        });
    }
    Ok(tabs)
}

/// Whether a label is a number. herdr labels an unnamed tab with its position.
/// A number that was set with `tab.rename` stays the same when tabs move, so
/// every number counts as automatic, as in Omarchy's shell hook.
fn is_number(label: &str) -> bool {
    !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit())
}

/// Decide the renames for one pass. The returned state maps each tab this
/// program renamed to its record, assuming every rename succeeds.
/// `resync` says that a tab can show an earlier label again: herdr restarted,
/// or a rename got no answer. At other times an earlier label on a tab is a
/// name that a person typed.
fn plan_renames(tabs: &[Tab], state: &State, resync: bool) -> (Vec<Rename>, State) {
    let mut new_state = state.clone();
    if resync {
        // Until then, a crash can bring a closed tab back.
        new_state.retain(|tab_id, _| tabs.iter().any(|t| &t.tab_id == tab_id));
    }
    let mut renames = Vec::new();
    for tab in tabs {
        let position = tab.position.to_string();
        let entry = state.get(&tab.tab_id);
        // The entry for this tab, if this program set the current label.
        let ours = entry.filter(|o| o.label.as_ref() == Some(&tab.label) || (resync && o.previous.contains(&tab.label)));
        let owned = is_number(&tab.label) || tab.folders.contains(&tab.label) || ours.is_some();
        if !owned {
            new_state.remove(&tab.tab_id); // a person named it; never touch it again
            continue;
        }
        let mut rename = |new: &str| {
            if new != tab.label {
                renames.push(Rename { tab_id: tab.tab_id.clone(), old: tab.label.clone(), new: new.to_string() });
            }
        };
        let Some(agent) = &tab.agent else {
            // The agent exited: give back the label the tab had before.
            if let Some(o) = ours {
                rename(o.original.as_deref().unwrap_or(&position));
                new_state.insert(tab.tab_id.clone(), o.clone().relabel(None));
            }
            continue;
        };
        let Some(label) = label_from_title(tab.title.as_deref().unwrap_or(""), agent) else {
            if let Some(o) = ours {
                new_state.insert(tab.tab_id.clone(), o.clone().relabel(Some(&tab.label)));
            }
            continue;
        };
        rename(&label);
        let original = match ours {
            Some(o) => o.original.clone(),
            None => (!is_number(&tab.label)).then(|| tab.label.clone()),
        };
        let record = entry.cloned().unwrap_or(Owned { label: None, previous: Vec::new(), original: None });
        new_state.insert(tab.tab_id.clone(), Owned { original, ..record.relabel(Some(&label)) });
    }
    (renames, new_state)
}

fn socket_path() -> PathBuf {
    match env::var_os("HERDR_SOCKET_PATH") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".config/herdr/herdr.sock"),
    }
}

fn connect() -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket_path())?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    Ok(stream)
}

fn send(stream: &mut UnixStream, method: &str, params: Value) -> io::Result<()> {
    let request = json!({"id": "herdr-tab-autoname", "method": method, "params": params});
    stream.write_all(format!("{request}\n").as_bytes())
}

/// Turn one reply line into its `result` object, or an error message.
fn parse_reply(method: &str, line: &str) -> Result<Value, String> {
    let reply: Value = serde_json::from_str(line).map_err(|e| format!("{method}: bad reply: {e}"))?;
    if let Some(result) = reply.get("result") {
        return Ok(result.clone());
    }
    let detail = match reply.get("error") {
        Some(Value::Object(e)) => e.get("code").and_then(Value::as_str).unwrap_or("error").to_string(),
        Some(other) => other.to_string(),
        None => "reply has no result".to_string(),
    };
    Err(format!("{method}: {detail}"))
}

/// Send one request to the herdr server and return its `result` object.
fn request(method: &str, params: Value) -> Result<Value, String> {
    let mut stream = connect().map_err(|e| format!("{method}: {e}"))?;
    send(&mut stream, method, params).map_err(|e| format!("{method}: {e}"))?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(|e| format!("{method}: {e}"))?;
    parse_reply(method, &line)
}

fn state_path() -> PathBuf {
    let home = env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home).join(".local/state/herdr-tab-autoname/state.json")
}

/// Read the state file text. Versions before 0.4.0 kept only the label, as a
/// string; such a tab gets its position back when the agent exits.
fn parse_state(text: &str) -> State {
    let Ok(Value::Object(map)) = serde_json::from_str(text) else { return State::new() };
    map.into_iter()
        .filter_map(|(tab_id, entry)| {
            let owned = match &entry {
                Value::String(label) => Owned { label: Some(label.clone()), previous: Vec::new(), original: None },
                Value::Object(_) => Owned {
                    label: str_field(&entry, "label").map(str::to_string),
                    previous: array(&entry, "previous").iter().filter_map(Value::as_str).map(str::to_string).collect(),
                    original: str_field(&entry, "original").map(str::to_string),
                },
                _ => return None,
            };
            Some((tab_id, owned))
        })
        .collect()
}

fn state_json(state: &State) -> Value {
    let entries = state.iter().map(|(tab_id, o)| (tab_id.clone(), json!({"label": o.label, "previous": o.previous, "original": o.original})));
    Value::Object(entries.collect())
}

fn load_state() -> State {
    fs::read_to_string(state_path()).map(|text| parse_state(&text)).unwrap_or_default()
}

fn save_state(state: &State) -> std::io::Result<()> {
    let path = state_path();
    let directory = path.parent().expect("state path has a parent");
    fs::create_dir_all(directory)?;
    let tmp = directory.join(format!(".state-{}.json", std::process::id()));
    let text = serde_json::to_string_pretty(&state_json(state)).expect("a JSON value serializes") + "\n";
    // The file holds chat titles, so only the owner may read it.
    let _ = fs::remove_file(&tmp);
    let write = || -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        file.write_all(text.as_bytes())?;
        // herdr syncs its own session file. If a power cut drops only this one,
        // the tab keeps the agent's name and looks like a person named it.
        file.sync_all()?;
        fs::rename(&tmp, &path)?;
        // The new state is in place, and some mounts cannot sync a folder.
        let _ = fs::File::open(directory).and_then(|d| d.sync_all());
        Ok(())
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Wait until no other copy of this program runs a pass. The lock ends when the
/// returned file closes. It is a separate file because each save replaces state.json.
fn lock_state() -> io::Result<fs::File> {
    let path = state_path().with_extension("lock");
    fs::create_dir_all(path.parent().expect("state path has a parent"))?;
    let file = fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path)?;
    file.lock()?;
    Ok(file)
}

/// Run one pass and return the planned or applied renames. `resync` goes to
/// `plan_renames`, and is then set for the next pass.
fn run_pass(dry_run: bool, resync: &mut bool, log: &dyn Fn(&str)) -> Result<Vec<Rename>, String> {
    let _lock = if dry_run { None } else { Some(lock_state().map_err(|e| format!("cannot lock state: {e}"))?) };
    let result = request("session.snapshot", json!({}))?;
    let snapshot = result.get("snapshot").ok_or("session.snapshot: reply has no snapshot")?;
    let tabs = tabs_from_snapshot(snapshot)?;
    let state = load_state();
    let (renames, new_state) = plan_renames(&tabs, &state, *resync);
    if dry_run {
        for r in &renames {
            log(&format!("{}: {} -> {}", r.tab_id, r.old, r.new));
        }
        return Ok(renames);
    }
    // Save first: after a stop between the two steps, the record knows both labels.
    if new_state != state {
        save_state(&new_state).map_err(|e| format!("cannot write state: {e}"))?;
    }
    *resync = false;
    for r in &renames {
        match request("tab.rename", json!({"tab_id": r.tab_id, "label": r.new})) {
            Ok(_) => log(&format!("{}: {} -> {}", r.tab_id, r.old, r.new)),
            Err(e) => {
                log(&format!("{}: rename failed: {e}", r.tab_id));
                *resync = true;
            }
        }
    }
    Ok(renames)
}

/// Decide whether one event line can change a tab name. `titles` holds the
/// last title seen for each pane, so that a `pane_updated` event without a
/// title change (a scroll or a folder change) does not cause a pass.
fn is_relevant(line: &str, titles: &mut HashMap<String, String>) -> bool {
    let Ok(message) = serde_json::from_str::<Value>(line) else { return false };
    let Some(event) = message.get("event").and_then(Value::as_str) else { return false };
    let data = message.get("data").unwrap_or(&Value::Null);
    match event.replace('.', "_").as_str() {
        "pane_updated" => {
            let pane = data.get("pane").unwrap_or(&Value::Null);
            let (Some(pane_id), Some(title)) = (str_field(pane, "pane_id"), str_field(pane, "terminal_title_stripped")) else {
                return false;
            };
            titles.insert(pane_id.to_string(), title.to_string()).as_deref() != Some(title)
        }
        "pane_closed" => {
            if let Some(pane_id) = str_field(data, "pane_id") {
                titles.remove(pane_id);
            }
            true
        }
        "pane_agent_detected" | "tab_created" | "tab_closed" | "tab_moved" | "tab_renamed" => true,
        _ => false,
    }
}

/// What the herdr server says about itself in reply to `ping`.
struct Server {
    version: String,
    protocol: u64,
}

fn ping() -> Result<Server, String> {
    let pong = request("ping", json!({}))?;
    Ok(Server {
        version: str_field(&pong, "version").unwrap_or("unknown").to_string(),
        protocol: pong.get("protocol").and_then(Value::as_u64).unwrap_or(0),
    })
}

/// A sentence about the protocol mismatch, or None when herdr speaks the supported protocol.
fn protocol_mismatch(server: &Server) -> Option<String> {
    (server.protocol != SUPPORTED_PROTOCOL).then(|| {
        format!(
            "herdr {} uses socket protocol {}, but herdr-tab-autoname {} was built for protocol {SUPPORTED_PROTOCOL}.",
            server.version,
            server.protocol,
            env!("CARGO_PKG_VERSION"),
        )
    })
}

enum SubscribeError {
    /// No server answered on the socket.
    Unreachable(String),
    /// The server answered but refused the subscription.
    Rejected(String),
}

/// Open the event subscription. Returns the stream, ready to read events.
fn subscribe() -> Result<BufReader<UnixStream>, SubscribeError> {
    let unreachable = |e: io::Error| SubscribeError::Unreachable(e.to_string());
    let mut stream = connect().map_err(unreachable)?;
    let subscriptions: Vec<Value> = SUBSCRIPTIONS.iter().map(|t| json!({"type": t})).collect();
    send(&mut stream, "events.subscribe", json!({"subscriptions": subscriptions})).map_err(unreachable)?;
    let mut events = BufReader::new(stream);
    let mut line = String::new();
    events.read_line(&mut line).map_err(unreachable)?;
    parse_reply("events.subscribe", &line).map_err(SubscribeError::Rejected)?;
    Ok(events)
}

/// Read one line. Returns Ok(true) for a full line, Ok(false) on a timeout
/// (a partial line stays in `line`), and Err when the connection ends.
/// `line` holds bytes, not a String: a timeout can fall inside a character, and
/// `read_line` drops the bytes it read when they are not valid UTF-8.
fn read_event(events: &mut BufReader<UnixStream>, line: &mut Vec<u8>, timeout: Option<Duration>) -> io::Result<bool> {
    events.get_ref().set_read_timeout(timeout)?;
    match events.read_until(b'\n', line) {
        Ok(0) => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the herdr server closed the connection")),
        Ok(_) if line.ends_with(b"\n") => Ok(true),
        Ok(_) => Ok(false),
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Run a pass and log its failure once, until a pass works again.
/// `hint` is added to the log line when herdr speaks another protocol.
fn pass_and_log(log: &dyn Fn(&str), pass_failing: &mut bool, resync: &mut bool, hint: Option<&str>) {
    match run_pass(false, resync, log) {
        Ok(_) => *pass_failing = false,
        Err(e) => {
            if !*pass_failing {
                match hint {
                    Some(hint) => log(&format!("pass failed: {e}. {hint}")),
                    None => log(&format!("pass failed: {e}")),
                }
            }
            *pass_failing = true;
        }
    }
}

/// Watch one connection until it ends. Each burst of relevant events gives one pass.
fn watch(mut events: BufReader<UnixStream>, log: &dyn Fn(&str), hint: Option<&str>) -> io::Error {
    let mut titles = HashMap::new();
    let mut pass_failing = false;
    let mut resync = true;
    let mut line = Vec::new();
    pass_and_log(log, &mut pass_failing, &mut resync, hint);
    loop {
        // Sleep until herdr sends an event. No timeout, so no wakeups while nothing changes.
        match read_event(&mut events, &mut line, None) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => return e,
        }
        let relevant = std::str::from_utf8(&line).is_ok_and(|l| is_relevant(l, &mut titles));
        line.clear();
        if !relevant {
            continue;
        }
        // Take in the rest of the burst, then run one pass.
        loop {
            match read_event(&mut events, &mut line, Some(SETTLE)) {
                Ok(true) => {
                    if let Ok(l) = std::str::from_utf8(&line) {
                        is_relevant(l, &mut titles);
                    }
                    line.clear();
                }
                Ok(false) => break,
                Err(e) => return e,
            }
        }
        pass_and_log(log, &mut pass_failing, &mut resync, hint);
    }
}

/// Run until stopped: connect, watch, and reconnect when the server goes away.
fn run_loop() -> ! {
    let log = |text: &str| println!("{text}");
    let retry = RETRY_INTERVAL.as_secs();
    // The last problem logged, so that a problem that repeats is logged once.
    let mut last_problem = String::new();
    let report = |last_problem: &mut String, problem: String| {
        if problem != *last_problem {
            log(&problem);
            *last_problem = problem;
        }
    };
    loop {
        let mismatch = match ping() {
            Ok(server) => protocol_mismatch(&server),
            Err(e) => {
                report(&mut last_problem, format!("waiting for the herdr server: {e} (retrying every {retry} s)"));
                thread::sleep(RETRY_INTERVAL);
                continue;
            }
        };
        match subscribe() {
            Ok(events) => {
                last_problem.clear();
                log("connected to the herdr server");
                let warning = mismatch.map(|m| format!("{m} If tabs stop getting names, update herdr-tab-autoname: {UPDATE_COMMAND}"));
                if let Some(warning) = &warning {
                    log(warning);
                }
                let error = watch(events, &log, warning.as_deref());
                log(&format!("disconnected: {error}"));
                thread::sleep(RECONNECT_DELAY);
            }
            Err(SubscribeError::Unreachable(e)) => {
                report(&mut last_problem, format!("waiting for the herdr server: {e} (retrying every {retry} s)"));
                thread::sleep(RETRY_INTERVAL);
            }
            Err(SubscribeError::Rejected(e)) => {
                let mismatch = mismatch.map(|m| m + " ").unwrap_or_default();
                report(
                    &mut last_problem,
                    format!("herdr refused the event subscription ({e}). {mismatch}Update herdr-tab-autoname: {UPDATE_COMMAND} (retrying every {retry} s)"),
                );
                thread::sleep(RETRY_INTERVAL);
            }
        }
    }
}

const USAGE: &str = "usage: herdr-tab-autoname [--once [--dry-run]] [--version]

Name herdr TUI tabs after the coding agent's live terminal title.

With no options, run until stopped and rename tabs when herdr reports a change.
  --once      run one pass and exit
  --dry-run   with --once, print the renames and change nothing
  --version   print the version and exit";

fn main() -> ExitCode {
    let (mut once, mut dry_run) = (false, false);
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--once" => once = true,
            "--dry-run" => dry_run = true,
            "-V" | "--version" => {
                println!("herdr-tab-autoname {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => {
                eprintln!("unknown option: {arg}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    if dry_run && !once {
        eprintln!("--dry-run needs --once\n\n{USAGE}");
        return ExitCode::from(2);
    }
    if !once {
        run_loop();
    }
    match run_pass(dry_run, &mut true, &|text| println!("{text}")) {
        Ok(renames) => {
            if renames.is_empty() {
                println!("no renames");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn labels_from_titles() {
        let full = "A".repeat(MAX_LEN);
        let cut = format!("{}…", "A".repeat(MAX_LEN - 1));
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("OC | Fix login redirect", "opencode", Some("Fix login redirect")),
            ("Fix login redirect", "claude", Some("Fix login redirect")),
            ("  Fix   login\tredirect ", "claude", Some("Fix login redirect")),
            ("", "claude", None),
            ("OC | ", "opencode", None),
            ("~/src/api", "claude", None),
            ("/home/user/src/api", "claude", None),
            ("user@laptop: ~", "claude", None),
            ("claude", "claude", None),
            ("Claude Code", "claude", None),
            ("OpenCode", "opencode", None),
            (&full, "claude", Some(&full)),
            (&format!("{full}A"), "claude", Some(&cut)),
            ("Herdr TUI automatic session naming", "claude", Some("Herdr TUI automatic ses…")),
            ("Ünïcödé títle that is long", "claude", Some("Ünïcödé títle that is l…")),
            ("Fix \u{202E}nigol\u{202C} page", "claude", Some("Fix nigol page")),
            ("\u{2067}Fix login\u{2069}\u{200B}", "claude", Some("Fix login")),
            ("\u{FEFF}\u{200D}", "claude", None),
            ("Fix\u{7}login\u{1b}", "claude", Some("Fix login")),
        ];
        for (title, agent, expected) in cases {
            assert_eq!(label_from_title(title, agent).as_deref(), *expected, "title {title:?}");
        }
    }

    fn tab(label: &str, agent: Option<&str>, title: Option<&str>) -> Tab {
        Tab {
            tab_id: "w1:t1".into(),
            position: 1,
            label: label.into(),
            folders: vec!["api".into()],
            agent: agent.map(Into::into),
            title: title.map(Into::into),
        }
    }

    fn owned(label: Option<&str>, previous: &[&str], original: Option<&str>) -> Owned {
        Owned { label: label.map(Into::into), previous: previous.iter().map(|p| p.to_string()).collect(), original: original.map(Into::into) }
    }

    /// State entries as (tab id, label set, original label).
    fn state(entries: &[(&str, &str, Option<&str>)]) -> State {
        entries.iter().map(|(k, label, original)| (k.to_string(), owned(Some(label), &[], *original))).collect()
    }

    #[test]
    fn plans_renames() {
        let rename = |old: &str, new: &str| Some(Rename { tab_id: "w1:t1".into(), old: old.into(), new: new.into() });
        let after = |label: &str, previous: &[&str], original: Option<&str>| Some(owned(Some(label), previous, original));
        let given_back = |previous: &[&str], original: Option<&str>| Some(owned(None, previous, original));
        type Case<'a> = (&'a str, Tab, State, Option<Rename>, Option<Owned>);
        let cases: Vec<Case> = vec![
            ("unnamed tab gets the title", tab("1", Some("claude"), Some("Fix login")), state(&[]), rename("1", "Fix login"), after("Fix login", &[], None)),
            ("label the program set follows the title", tab("Old title", Some("claude"), Some("New title")), state(&[("w1:t1", "Old title", Some("api"))]), rename("Old title", "New title"), after("New title", &["Old title"], Some("api"))),
            ("tab a person named is not changed", tab("backend", Some("claude"), Some("Fix login")), state(&[]), None, None),
            ("a person renamed it after the program: let go", tab("backend", Some("claude"), Some("Fix login")), state(&[("w1:t1", "Old title", None)]), None, None),
            ("tab named after its folder by a shell hook gets the title", tab("api", Some("claude"), Some("Fix login")), state(&[]), rename("api", "Fix login"), after("Fix login", &[], Some("api"))),
            ("folder-named tab with no agent keeps its name", tab("api", None, None), state(&[]), None, None),
            ("tab with no agent keeps its number", tab("1", None, None), state(&[]), None, None),
            ("agent exited: the folder name comes back", tab("Old title", None, None), state(&[("w1:t1", "Old title", Some("api"))]), rename("Old title", "api"), given_back(&["Old title"], Some("api"))),
            ("agent exited: the position comes back", tab("Old title", None, None), state(&[("w1:t1", "Old title", None)]), rename("Old title", "1"), given_back(&["Old title"], None)),
            ("agent exited from a tab a person renamed: no change", tab("backend", None, None), state(&[("w1:t1", "Old title", Some("api"))]), None, None),
            ("title that gives no label changes nothing", tab("1", Some("claude"), Some("~/src/api")), state(&[]), None, None),
            ("title that gives no label keeps the entry", tab("Fix login", Some("claude"), Some("claude")), state(&[("w1:t1", "Fix login", Some("api"))]), None, after("Fix login", &[], Some("api"))),
            ("same label again is not a rename", tab("Fix login", Some("claude"), Some("Fix login")), state(&[("w1:t1", "Fix login", None)]), None, after("Fix login", &[], None)),
            ("a number that is no longer the position gets the title", tab("2", Some("claude"), Some("Fix login")), state(&[]), rename("2", "Fix login"), after("Fix login", &[], None)),
        ];
        for (name, t, s, want_rename, want_entry) in cases {
            let (renames, new_state) = plan_renames(&[t], &s, false);
            assert_eq!(renames.into_iter().next(), want_rename, "{name}");
            assert_eq!(new_state.get("w1:t1").cloned(), want_entry, "{name}");
        }
    }

    #[test]
    fn recovers_an_earlier_label_only_after_a_restart() {
        // (name, tab after the restart, record, label that the tab must end with)
        let cases = [
            ("crash after a title change", tab("Title A", None, None), owned(Some("Title B"), &["Title A"], Some("api")), "api"),
            ("crash after the agent exited", tab("Title A", None, None), owned(None, &["Title A"], Some("api")), "api"),
            ("the agent runs again with a new title", tab("Title A", Some("claude"), Some("Title C")), owned(Some("Title B"), &["Title A"], Some("api")), "Title C"),
            ("the agent runs again with a generic title", tab("Title A", Some("claude"), Some("Claude Code")), owned(Some("Title B"), &["Title A"], Some("api")), "Title A"),
        ];
        for (name, mut t, record, want) in cases {
            let before = State::from([("w1:t1".to_string(), record)]);
            let (renames, _) = plan_renames(std::slice::from_ref(&t), &before, false);
            assert!(renames.is_empty(), "{name}: without a restart, a person typed that label");

            let (renames, state) = plan_renames(std::slice::from_ref(&t), &before, true);
            assert_eq!(renames.first().map_or(t.label.as_str(), |r| &r.new), want, "{name}");

            t.label = want.into();
            (t.agent, t.title) = (None, None);
            let (renames, _) = plan_renames(std::slice::from_ref(&t), &state, false);
            assert_eq!(renames.first().map_or(t.label.as_str(), |r| &r.new), "api", "{name}: the old name comes back when the agent exits");
        }
    }

    #[test]
    fn keeps_a_closed_tab_until_a_restart() {
        let closed = state(&[("w1:t1", "Fix login", Some("api"))]);
        let (_, after_close) = plan_renames(&[], &closed, false);
        let (renames, _) = plan_renames(&[tab("Fix login", None, None)], &after_close, true);
        assert_eq!(renames[0].new, "api", "a tab that a crash brings back gets its old name");
        assert!(plan_renames(&[], &closed, true).1.is_empty(), "a restart drops tabs that are gone");
    }

    #[test]
    fn remembers_a_limited_number_of_labels() {
        let mut state = State::new();
        for n in 0..30 {
            let label = if n == 0 { "api".to_string() } else { format!("Title {}", n - 1) };
            state = plan_renames(&[tab(&label, Some("claude"), Some(&format!("Title {n}")))], &state, false).1;
        }
        assert_eq!(state["w1:t1"].previous.len(), MAX_PREVIOUS);
        assert_eq!(state["w1:t1"].previous.last().unwrap(), "Title 28", "the newest labels stay");
    }

    #[test]
    fn reads_and_writes_state() {
        let mut s = state(&[("w1:t1", "Fix login", Some("api")), ("w1:t2", "Fix logout", None)]);
        s.insert("w1:t3".into(), owned(None, &["Title A", "Title B"], Some("web")));
        assert_eq!(parse_state(&state_json(&s).to_string()), s, "the state survives a round trip");
        let legacy = parse_state(r#"{"w1:t1": "Fix login", "w1:t2": 7}"#);
        assert_eq!(legacy, state(&[("w1:t1", "Fix login", None)]), "an old string entry has no original label");
        let version_0_4 = parse_state(r#"{"w1:t1": {"label": "Fix login", "original": "api"}}"#);
        assert_eq!(version_0_4, state(&[("w1:t1", "Fix login", Some("api"))]), "an entry without earlier labels is valid");
        assert!(parse_state("not json").is_empty(), "a bad file gives an empty state");
    }

    #[test]
    fn reads_snapshots() {
        let snapshot = json!({
            "tabs": [
                {"workspace_id": "w1", "tab_id": "w1:t1", "number": 1, "label": "1"},
                {"workspace_id": "w1", "tab_id": "w1:t2", "number": 4, "label": "2"},
                {"workspace_id": "w2", "tab_id": "w2:t7", "number": 7, "label": "1"},
            ],
            "panes": [
                {"tab_id": "w1:t1", "pane_id": "w1:p2", "cwd": "/home/user/src/api", "foreground_cwd": "/home/user/src/api"},
                {"tab_id": "w1:t1", "pane_id": "w1:p3", "cwd": "/home/user/src/web", "foreground_cwd": "/home/user/src/web/app"},
                {"tab_id": "w2:t7", "pane_id": "w2:p1", "cwd": "/"},
            ],
            "layouts": [
                {"tab_id": "w1:t1", "focused_pane_id": "w1:p3"},
                {"tab_id": "w1:t2", "focused_pane_id": "w1:p9"},
            ],
            "agents": [
                {"tab_id": "w1:t1", "pane_id": "w1:p2", "agent": "claude", "terminal_title_stripped": "Lower pane"},
                {"tab_id": "w1:t1", "pane_id": "w1:p3", "agent": "opencode", "terminal_title_stripped": "OC | Focused"},
                {"tab_id": "w1:t2", "pane_id": "w1:p10", "agent": "claude", "terminal_title_stripped": "Pane ten"},
                {"tab_id": "w1:t2", "pane_id": "w1:p4", "agent": "claude", "terminal_title_stripped": "Pane four"},
            ],
        });
        let tabs = tabs_from_snapshot(&snapshot).unwrap();
        assert_eq!(tabs[0].title.as_deref(), Some("OC | Focused"), "the focused agent pane wins in a split tab");
        assert_eq!(tabs[1].title.as_deref(), Some("Pane four"), "else the agent pane with the lowest number wins");
        assert_eq!(tabs.iter().map(|t| t.position).collect::<Vec<_>>(), [1, 2, 1], "position counts per workspace");
        assert_eq!(tabs[0].folders, ["api", "web", "app"], "every pane folder of the tab, once each");
        assert!(tabs[1].folders.is_empty(), "a tab with no pane data has no folders");
        assert_eq!(tabs[2].folders, ["/"], "the root folder is named /");
        let (renames, _) = plan_renames(&tabs[1..2], &State::new(), false);
        assert_eq!(renames[0].new, "Pane four", "an unnamed tab whose number differs from its position is renamed");
        assert!(tabs_from_snapshot(&json!({"tabs": [{"tab_id": "x"}]})).is_err(), "a malformed tab is an error");
    }
    #[test]
    fn filters_events() {
        let mut titles = HashMap::new();
        let pane = |title: &str| json!({"event": "pane_updated", "data": {"pane": {"pane_id": "w1:p1", "terminal_title_stripped": title}}}).to_string();
        assert!(is_relevant(&pane("Fix login"), &mut titles), "a new pane title counts");
        assert!(!is_relevant(&pane("Fix login"), &mut titles), "the same title again does not count");
        assert!(is_relevant(&pane("Fix logout"), &mut titles), "a changed title counts");
        for event in ["tab_created", "tab_closed", "tab_moved", "tab_renamed", "pane_agent_detected", "tab.moved"] {
            assert!(is_relevant(&json!({"event": event, "data": {}}).to_string(), &mut titles), "{event} counts");
        }
        assert!(is_relevant(&json!({"event": "pane_closed", "data": {"pane_id": "w1:p1"}}).to_string(), &mut titles));
        assert!(titles.is_empty(), "a closed pane is forgotten");
        assert!(!is_relevant(&json!({"event": "pane_focused", "data": {}}).to_string(), &mut titles), "focus does not count");
        assert!(!is_relevant("not json", &mut titles), "a bad line does not count");
        assert!(!is_relevant(&json!({"id": "x", "result": {}}).to_string(), &mut titles), "a reply is not an event");
    }

    #[test]
    fn reads_an_event_split_inside_a_character() {
        let (mut server, client) = UnixStream::pair().unwrap();
        let mut events = BufReader::new(client);
        let event = "{\"title\":\"caf\u{e9}\"}\n".as_bytes();
        let cut = event.len() - 4; // between the two bytes of é
        let mut line = Vec::new();
        server.write_all(&event[..cut]).unwrap();
        assert!(!read_event(&mut events, &mut line, Some(SETTLE)).unwrap(), "a partial line is not a full event");
        server.write_all(&event[cut..]).unwrap();
        assert!(read_event(&mut events, &mut line, Some(SETTLE)).unwrap(), "the rest of the line completes the event");
        assert_eq!(line, event, "no byte is lost");
    }

    #[test]
    fn parses_replies() {
        assert_eq!(parse_reply("m", r#"{"id":"x","result":{"type":"ok"}}"#), Ok(json!({"type": "ok"})));
        assert_eq!(parse_reply("m", r#"{"id":"x","error":{"code":"server_not_running","message":"no"}}"#), Err("m: server_not_running".into()));
        assert!(parse_reply("m", "").is_err(), "an empty reply is an error");
        assert!(parse_reply("m", r#"{"id":"x"}"#).is_err(), "a reply without a result is an error");
    }

    #[test]
    fn warns_about_other_protocols() {
        let server = |protocol| Server { version: "9.9.9".into(), protocol };
        assert!(protocol_mismatch(&server(SUPPORTED_PROTOCOL)).is_none(), "the supported protocol gives no warning");
        let mismatch = protocol_mismatch(&server(23)).expect("another protocol gives a warning");
        assert!(mismatch.starts_with("herdr 9.9.9 uses socket protocol 23"), "{mismatch}");
        assert!(mismatch.ends_with(&format!("built for protocol {SUPPORTED_PROTOCOL}.")), "{mismatch}");
    }
}
