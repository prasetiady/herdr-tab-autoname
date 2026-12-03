# Plan: automatic tab names in the herdr TUI

Status: built and verified on 2026-12-03. Every check below passed. The perf check measured 1.19 seconds of CPU in 632 seconds (0.19%), under the limit of 6 seconds in 10 minutes.

## Goal

In the herdr TUI, a tab that you did not name shows only its number. herdr-app shows the agent's live terminal title instead, for example "Fix login redirect". This plan adds the same behavior to the TUI with a small background script. The script renames tabs through the herdr CLI. You change no herdr config and no herdr package files.

## What changes

- A new script, `~/.local/bin/herdr-tab-autoname`, written in Python with the standard library only. It runs `/usr/bin/python3`, so it does not depend on the mise Python.
- A new systemd user unit, `~/.config/systemd/user/herdr-tab-autoname.service`, that keeps the script running.
- A state file that the script writes, `~/.local/state/herdr-tab-autoname/state.json`.

Nothing else changes. To remove the feature, stop and delete the unit, then delete the script and the state file. The tab names that the script set stay until you rename those tabs.

## Facts this plan depends on

These were checked against herdr 0.9.5 on Linux.

1. One call, `herdr api snapshot`, returns all the data the script needs:
   - `tabs[]` has `workspace_id`, `tab_id`, `number`, and `label`, in display order within each workspace. An unnamed tab has `label` equal to its 1-based position in its workspace as text, for example `"2"`. This is not the `number` field: a tab with `number` 4 that is second in its workspace shows `"2"`. (Corrected during step 3. The first draft said `number`, and scenario D failed because of it.)
   - `agents[]` has `tab_id`, `pane_id`, `agent` (for example `claude` or `opencode`), and `terminal_title_stripped` (the title without the status glyph).
   - `layouts[]` has `tab_id` and `focused_pane_id`.
2. `herdr api snapshot` takes about 3 ms (measured with `time`). A check every 2 seconds costs almost nothing.
3. `herdr tab rename <TAB_ID> <LABEL>` sets the label at once.
4. **`herdr tab rename <TAB_ID> ""` does not bring the number back.** The label becomes an empty string, and the tab shows no name. I tested this on a scratch tab and then closed it. The CLI has no command that clears a name. So the script must never rename a tab to an empty string.
5. The API has a subscription stream, but it has no event for a title change. Polling is simpler and is fast enough (fact 2), so the script polls.
5a. When no server is running, every `herdr` CLI command exits 1 at once with the error code `server_not_running` as JSON on stderr. The CLI does not start a server.
6. The herdr server is not a systemd service. The TUI starts it (`/usr/bin/herdr server`). The script must keep running when the server is down, and continue when the server comes back.
7. Agents set titles such as `OC | Fix login redirect` (OpenCode) and `Fix login redirect` (Claude Code). A tab that you named, for example `api`, must keep its name.

## Order of work and dependencies

This is not a git repository, so the units are steps, not pull requests. Each step ends with a check that passes or fails.

| Step | Depends on | Files it may touch |
| --- | --- | --- |
| 1. Title to label rules | nothing | `~/.local/bin/herdr-tab-autoname` |
| 2. One reconcile pass | step 1 | `~/.local/bin/herdr-tab-autoname`, the state file |
| 3. Loop and systemd unit | step 2 | `~/.local/bin/herdr-tab-autoname`, `~/.config/systemd/user/herdr-tab-autoname.service` |

The steps run in order. They touch the same script, so they cannot run in parallel.

## Step 1: title to label rules

- [x] Depends on: nothing.
- [x] Files: `~/.local/bin/herdr-tab-autoname` (a pure function `label_from_title(title, agent)`, plus a `--self-test` flag).
- [x] Change: turn an agent's `terminal_title_stripped` into a tab label, or into "no label". The rules copy herdr-app's `label()` in `~/.config/herdr-app/mods/tabs/main.js`:
  - Remove a known agent prefix. The first entry is `OC | ` for OpenCode. The prefixes live in one table at the top of the script.
  - Return "no label" when the result is empty, starts with `~` or `/` (a path), contains `@` (a `user@host` title), or is the same as the agent name (for example `claude`).
  - Cut the label to 24 characters, with `…` as the last character, when it is longer.
- [x] Result: `--self-test` prints one line per case and exits 0.
- [x] Unit check: `herdr-tab-autoname --self-test` passes a table that has the titles from fact 7, plus one case for each "no label" rule and one case for the 24-character cut.
- [x] Live check: n/a, because this step does not touch herdr.
- [x] Perf check: n/a.

## Step 2: one reconcile pass

- [x] Depends on: step 1.
- [x] Files: `~/.local/bin/herdr-tab-autoname` (a `--once` flag and a `--dry-run` flag), and the state file.
- [x] Change: one pass reads the snapshot, decides which tabs to rename, and renames them. The pass works from the current state only, so two passes in a row give the same result as one (idempotent).
  1. Read `herdr api snapshot`. If the command fails or times out after 2 seconds, end the pass and do nothing.
  2. For each tab, find its agent pane. Use the tab's focused pane if an agent runs in it. If not, use the agent pane with the lowest pane number. If the tab has no agent, skip the tab.
  3. Make the new label with `label_from_title`. If the result is "no label", skip the tab.
  4. Decide who owns the current label:
     - The script may rename the tab if the current label is the tab's position as text (the tab has no name).
     - The script may rename the tab if the current label is the same as the last label that the script set for this `tab_id` (from the state file).
     - In all other cases you named the tab, so the script does not touch it. This keeps any name you set with the `rename_tab` key.
  5. If the new label is different from the current label, run `herdr tab rename`, then save the new label in the state file.
  6. Remove state entries for tabs that no longer exist.
  7. Write the state file to a temporary file and then rename it into place, so that a crash cannot leave half a file. If the state file is missing or does not parse, start with an empty state.
- [x] Result: `--once --dry-run` prints each planned rename as `tab_id: old -> new` and changes nothing. `--once` does the renames.
- [x] Unit check: n/a for the full pass. Steps 3 to 5 are a pure function of (snapshot, state), and `--self-test` covers it with these cases:
  - An unnamed tab gets a new label.
  - A tab with the script's old label gets a new label.
  - A tab that you named is not changed.
  - A tab with no agent is not changed.
  - A title that gives "no label" does not change the tab.
- [x] Live check, scenario A: run `--once --dry-run` on the current session. Have one unnamed tab with OpenCode, one unnamed tab with Claude Code, one tab that you named, and one tab with only a shell. It passes if it plans a rename for each agent tab, with the `OC | ` prefix removed, and plans nothing for the named tab or the shell tab.
- [x] Live check, scenario B: run `--once`. It passes if `herdr tab list` shows the new labels, and a second `--once` prints no renames.
- [x] Live check, scenario C: rename an agent tab by hand with the `rename_tab` key, and then run `--once`. It passes if the label you typed stays.
- [x] Perf check: n/a, because one pass is one 3 ms call plus at most one rename for each tab.

## Step 3: loop and systemd unit

- [x] Depends on: step 2.
- [x] Files: `~/.local/bin/herdr-tab-autoname` (the default mode runs a pass every 2 seconds), and `~/.config/systemd/user/herdr-tab-autoname.service`.
- [x] Change: with no flags, the script runs a pass, sleeps 2 seconds, and repeats. A failed pass does not stop the loop. The script logs one line when passes start to fail and one line when they work again, so a TUI that is closed all day does not fill the journal. The unit has `ExecStart=%h/.local/bin/herdr-tab-autoname`, `Restart=on-failure`, and `WantedBy=default.target`.
- [x] Result: after `systemctl --user enable --now herdr-tab-autoname`, new agent tabs get a name within about 2 seconds after the agent sets its title.
- [x] Unit check: n/a.
- [x] Live check, scenario D: open a new tab, start `claude`, and send one prompt. It passes if the tab label changes from its number to the chat title within 5 seconds of the title change in the snapshot.
- [x] Live check, scenario E: run the script with `HERDR_SOCKET_PATH` set to a socket that does not exist, for 5 seconds. It passes if the script keeps running and logs exactly one `waiting for the herdr server: ... server_not_running` line. This tests the case when the server is down, without stopping your real server.
- [x] Perf check: the metric is the CPU time of the service. The probe is `systemctl --user show herdr-tab-autoname -p CPUUsageNSec` read 10 minutes apart. There is no trunk baseline, because the service is new. It fails if it uses more than 6 seconds of CPU in 10 minutes (1%).

## Decisions

The operator made these choices on 2026-12-03.

1. **When the agent exits, the tab keeps the last chat title.** The CLI cannot bring the number back (fact 4). The script still updates the title if a new agent starts in that tab.
2. **Tabs with no agent keep their number.** The script does not touch them.
3. **Tab names stop at 24 characters**, with `…` at the end of a longer title. (Changed from 32 to 20 during the build, then to 24 after use.)
4. **The script uses the default session only.** It does not rename tabs in sessions that `herdr --session <name>` starts.

## What this plan does not do

- It does not change herdr itself. If the herdr developers add a tab label format, for example `tab_label = "{terminal_title}"` with the tokens that `window_title` already accepts, you can delete this script.
- It does not name tabs on a remote machine (`--remote`) unless the script also runs on that machine.

## What stays unproven

- That the snapshot keeps display order after you move a tab with `move_tab_previous` or `move_tab_next`. The CLI has no move command, so the build did not test it. If the order is wrong, the script skips an unnamed tab that you moved, because its label does not match the position the script expects. Tabs that the script already named are not affected, because the state file identifies them.

## Rust rewrite

On 2026-12-03 the Python script was rewritten in Rust (`src/main.rs`), with the same rules, the same state file, and the same unit file. One change came with it: while passes fail, for example when no herdr server runs, the program checks every 30 seconds instead of every 2.

- The `cargo test` tests cover the same cases as the Python `--self-test`, plus a non-ASCII title.
- Live, the Rust binary planned the same renames as the Python script, renamed a handed-back tab after 1.6 seconds, and kept a manual name.
- With a fake `herdr` that failed for the first 10 seconds, the program logged one line, checked again at second 30, and then ran a pass every 2 seconds.
- The service's resident memory dropped from 17.8 MB to 2.8 MB.
- CPU dropped from 0.188% to 0.160% of one core (0.96 seconds in 10 minutes). Most of each pass is the `herdr api snapshot` child process, which the rewrite does not change.

## Event-driven version

Later on 2026-12-03 the polling loop was replaced, to use as little battery as possible. The program now talks to the herdr socket directly and no longer starts the `herdr` CLI.

- It subscribes to `pane.updated`, `pane.agent_detected`, `pane.closed`, `tab.created`, `tab.closed`, `tab.moved`, and `tab.renamed`. A `pane.updated` event counts only when the pane's title changed. After an event it waits 250 ms for more, then runs one pass with `session.snapshot` and `tab.rename`.
- A prototype showed that each terminal title change fires one `pane.updated` event that carries the new title, and that a working Claude Code pane sent no events in 10 seconds.
- `tab.move` showed that the snapshot keeps display order after a move. This settles the last unproven item above.
- Live, a handed-back tab got its name after 370 ms, a new agent tab 320 ms after its title changed, and a manual name stayed.
- With a fake server, the program reconnected 2 seconds after the connection dropped, logged one line while the server was down, and reconnected on the next 30-second retry.
- In one minute with no changes, the service had 0 context switches and used 0 ms of CPU. The polling version ran 30 passes a minute, each with one process start.
- The unit now sets `Nice=19`, `CPUSchedulingPolicy=idle`, and `IOSchedulingClass=idle`.
- The program depends on herdr's socket protocol (version 22). If a herdr update changes it, the program logs the error, for example `events.subscribe: invalid_request`, and retries every 30 seconds.

