//! Name herdr TUI tabs after the coding agent's live terminal title.
//!
//! herdr-app shows an agent's terminal title (for example the Claude Code chat
//! summary) on a tab that nobody named. The herdr TUI shows only the tab's
//! position. This program polls `herdr api snapshot` and renames such tabs with
//! `herdr tab rename`. A name that a person gave a tab is never changed: a tab
//! is renamed only while its label is its position, or is the label this
//! program set last time (kept in a state file).

use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const MAX_LEN: usize = 24;
/// Time between passes while the herdr server answers.
const INTERVAL: Duration = Duration::from_secs(2);
/// Time between passes while passes fail, for example when no server runs.
const FAILING_INTERVAL: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(2);

/// Prefixes that an agent puts before the useful part of its title.
const TITLE_PREFIXES: &[&str] = &["OC |"];

/// Titles that name the agent program rather than the work.
const GENERIC_TITLES: &[&str] = &["claude", "claude code", "opencode", "codex", "gemini", "terminal"];

/// Tab id to the label this program set on that tab.
type State = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq)]
struct Tab {
    tab_id: String,
    /// 1-based position in its workspace. An unnamed tab shows this as its label.
    position: usize,
    label: String,
    agent: Option<String>,
    title: Option<String>,
}

#[derive(Debug, PartialEq)]
struct Rename {
    tab_id: String,
    old: String,
    new: String,
}

enum PassError {
    /// The herdr CLI failed: no server, a timeout, or an error reply.
    Herdr(String),
    /// Anything else: an unexpected snapshot or a failed state write.
    Other(String),
}

fn is_path(text: &str) -> bool {
    let mut chars = text.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some('~' | '/'), _, _) => true,
        (Some(c), Some(':'), Some('\\')) => c.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Return the tab label for an agent title, or None when the title is not useful.
fn label_from_title(title: &str, agent: &str) -> Option<String> {
    let mut text = title.split_whitespace().collect::<Vec<_>>().join(" ");
    for prefix in TITLE_PREFIXES {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim().to_string();
        }
    }
    let text = text.trim_start_matches('-').trim(); // the herdr CLI would read a leading "-" as a flag
    if text.is_empty() || is_path(text) || text.contains('@') {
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
    Some(text.to_string())
}

fn pane_number(pane_id: &str) -> u64 {
    pane_id
        .rsplit_once(":p")
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(u64::MAX)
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
            agent: lead.and_then(|a| str_field(a, "agent")).map(str::to_string),
            title: lead.and_then(|a| str_field(a, "terminal_title_stripped")).map(str::to_string),
        });
    }
    Ok(tabs)
}

/// Decide the renames for one pass. The returned state maps each tab this
/// program owns to the label it set, assuming every rename succeeds.
fn plan_renames(tabs: &[Tab], state: &State) -> (Vec<Rename>, State) {
    let mut new_state: State = state
        .iter()
        .filter(|(tab_id, _)| tabs.iter().any(|t| &t.tab_id == *tab_id))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut renames = Vec::new();
    for tab in tabs {
        let owned = tab.label == tab.position.to_string() || Some(&tab.label) == state.get(&tab.tab_id);
        if !owned {
            new_state.remove(&tab.tab_id); // a person named it; never touch it again
            continue;
        }
        let Some(agent) = &tab.agent else { continue };
        let Some(label) = label_from_title(tab.title.as_deref().unwrap_or(""), agent) else { continue };
        if label != tab.label {
            renames.push(Rename { tab_id: tab.tab_id.clone(), old: tab.label.clone(), new: label.clone() });
        }
        new_state.insert(tab.tab_id.clone(), label);
    }
    (renames, new_state)
}

/// Run a herdr CLI command and return its `result` object.
fn herdr(args: &[&str]) -> Result<Value, String> {
    let what = format!("herdr {} {}", args[0], args[1]);
    let mut child = Command::new("herdr")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{what}: {e}"))?;
    // Read stdout on a thread so that a large snapshot cannot fill the pipe and block the child.
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("{what}: {e}"))? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{what}: timed out after {} s", TIMEOUT.as_secs()));
        }
        thread::sleep(Duration::from_millis(1));
    };
    let out = reader.join().unwrap_or_default();
    let mut err = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut err); // error replies are short
    }
    // Replies are JSON on stdout; errors are JSON on stderr.
    let reply = [&out, &err]
        .iter()
        .find_map(|s| serde_json::from_str::<Value>(s).ok().filter(Value::is_object))
        .unwrap_or_else(|| Value::Object(Map::new()));
    match reply.get("result") {
        Some(result) if status.success() => Ok(result.clone()),
        _ => {
            let detail = match reply.get("error") {
                Some(Value::Object(e)) => e.get("code").and_then(Value::as_str).map(str::to_string),
                Some(Value::String(e)) => Some(e.clone()),
                _ => None,
            }
            .or_else(|| Some(if err.trim().is_empty() { out.trim() } else { err.trim() }.to_string()).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| format!("exit {status}"));
            Err(format!("{what}: {detail}"))
        }
    }
}

fn state_path() -> PathBuf {
    let home = env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home).join(".local/state/herdr-tab-autoname/state.json")
}

fn load_state() -> State {
    let Ok(text) = fs::read_to_string(state_path()) else { return State::new() };
    let Ok(Value::Object(map)) = serde_json::from_str(&text) else { return State::new() };
    map.into_iter().filter_map(|(k, v)| Some((k, v.as_str()?.to_string()))).collect()
}

fn save_state(state: &State) -> std::io::Result<()> {
    let path = state_path();
    let directory = path.parent().expect("state path has a parent");
    fs::create_dir_all(directory)?;
    let tmp = directory.join(format!(".state-{}.json", std::process::id()));
    let text = serde_json::to_string_pretty(state).expect("a string map serializes");
    fs::write(&tmp, text + "\n").and_then(|_| fs::rename(&tmp, &path)).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Run one pass and return the planned or applied renames.
fn run_pass(dry_run: bool, log: &dyn Fn(&str)) -> Result<Vec<Rename>, PassError> {
    let result = herdr(&["api", "snapshot"]).map_err(PassError::Herdr)?;
    let snapshot = result
        .get("snapshot")
        .ok_or_else(|| PassError::Other("snapshot reply has no snapshot".into()))?;
    let tabs = tabs_from_snapshot(snapshot).map_err(PassError::Other)?;
    let state = load_state();
    let (renames, mut new_state) = plan_renames(&tabs, &state);
    for r in &renames {
        if dry_run {
            log(&format!("{}: {} -> {}", r.tab_id, r.old, r.new));
            continue;
        }
        match herdr(&["tab", "rename", &r.tab_id, &r.new]) {
            Ok(_) => log(&format!("{}: {} -> {}", r.tab_id, r.old, r.new)),
            Err(e) => {
                log(&format!("{}: rename failed: {e}", r.tab_id));
                match state.get(&r.tab_id) {
                    Some(old) => new_state.insert(r.tab_id.clone(), old.clone()),
                    None => new_state.remove(&r.tab_id),
                };
            }
        }
    }
    if !dry_run && new_state != state {
        save_state(&new_state).map_err(|e| PassError::Other(format!("cannot write state: {e}")))?;
    }
    Ok(renames)
}

/// Run passes until stopped. Log a failure once, when passes start failing.
fn run_loop() -> ! {
    let log = |text: &str| println!("{text}");
    let mut failing: Option<bool> = None;
    loop {
        match run_pass(false, &log) {
            Ok(_) => {
                if failing != Some(false) {
                    log("connected to the herdr server");
                }
                failing = Some(false);
            }
            Err(error) => {
                if failing != Some(true) {
                    let retry = FAILING_INTERVAL.as_secs();
                    match error {
                        PassError::Herdr(e) => log(&format!("waiting for the herdr server: {e} (retrying every {retry} s)")),
                        PassError::Other(e) => log(&format!("pass failed: {e} (retrying every {retry} s)")),
                    }
                }
                failing = Some(true);
            }
        }
        thread::sleep(if failing == Some(true) { FAILING_INTERVAL } else { INTERVAL });
    }
}

const USAGE: &str = "usage: herdr-tab-autoname [--once [--dry-run]]

Name herdr TUI tabs after the coding agent's live terminal title.

With no options, run a pass every 2 seconds (every 30 seconds while passes fail).
  --once      run one pass and exit
  --dry-run   with --once, print the renames and change nothing";

fn main() -> ExitCode {
    let (mut once, mut dry_run) = (false, false);
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--once" => once = true,
            "--dry-run" => dry_run = true,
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
    match run_pass(dry_run, &|text| println!("{text}")) {
        Ok(renames) => {
            if renames.is_empty() {
                println!("no renames");
            }
            ExitCode::SUCCESS
        }
        Err(PassError::Herdr(e) | PassError::Other(e)) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
            ("C:\\src\\api", "claude", None),
            ("user@laptop: ~", "claude", None),
            ("claude", "claude", None),
            ("Claude Code", "claude", None),
            ("OpenCode", "opencode", None),
            ("--dry-run deploy", "claude", Some("dry-run deploy")),
            ("--/tmp/x", "claude", None),
            ("-claude", "claude", None),
            (&full, "claude", Some(&full)),
            (&format!("{full}A"), "claude", Some(&cut)),
            ("Herdr TUI automatic session naming", "claude", Some("Herdr TUI automatic ses…")),
            ("Ünïcödé títle that is long", "claude", Some("Ünïcödé títle that is l…")),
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
            agent: agent.map(Into::into),
            title: title.map(Into::into),
        }
    }

    fn state(entries: &[(&str, &str)]) -> State {
        entries.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn plans_renames() {
        let rename = |old: &str, new: &str| Some(Rename { tab_id: "w1:t1".into(), old: old.into(), new: new.into() });
        type Case<'a> = (&'a str, Tab, State, Option<Rename>, Option<&'a str>);
        let cases: Vec<Case> = vec![
            ("unnamed tab gets the title", tab("1", Some("claude"), Some("Fix login")), state(&[]), rename("1", "Fix login"), Some("Fix login")),
            ("label the program set follows the title", tab("Old title", Some("claude"), Some("New title")), state(&[("w1:t1", "Old title")]), rename("Old title", "New title"), Some("New title")),
            ("tab a person named is not changed", tab("api", Some("claude"), Some("Fix login")), state(&[]), None, None),
            ("a person renamed it after the program: let go", tab("api", Some("claude"), Some("Fix login")), state(&[("w1:t1", "Old title")]), None, None),
            ("tab with no agent keeps its number", tab("1", None, None), state(&[]), None, None),
            ("agent exited: the last title stays", tab("Old title", None, None), state(&[("w1:t1", "Old title")]), None, Some("Old title")),
            ("title that gives no label changes nothing", tab("1", Some("claude"), Some("~/src/api")), state(&[]), None, None),
            ("same label again is not a rename", tab("Fix login", Some("claude"), Some("Fix login")), state(&[("w1:t1", "Fix login")]), None, Some("Fix login")),
        ];
        for (name, t, s, want_rename, want_entry) in cases {
            let (renames, new_state) = plan_renames(&[t], &s);
            assert_eq!(renames.into_iter().next(), want_rename, "{name}");
            assert_eq!(new_state.get("w1:t1").map(String::as_str), want_entry, "{name}");
        }
        let (_, new_state) = plan_renames(&[], &state(&[("w9:t9", "Gone")]));
        assert!(new_state.is_empty(), "state entries for closed tabs are removed");
    }

    #[test]
    fn reads_snapshots() {
        let snapshot = json!({
            "tabs": [
                {"workspace_id": "w1", "tab_id": "w1:t1", "number": 1, "label": "1"},
                {"workspace_id": "w1", "tab_id": "w1:t2", "number": 4, "label": "2"},
                {"workspace_id": "w2", "tab_id": "w2:t7", "number": 7, "label": "1"},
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
        let (renames, _) = plan_renames(&tabs[1..2], &State::new());
        assert_eq!(renames[0].new, "Pane four", "an unnamed tab whose number differs from its position is renamed");
        assert!(tabs_from_snapshot(&json!({"tabs": [{"tab_id": "x"}]})).is_err(), "a malformed tab is an error");
    }
}
