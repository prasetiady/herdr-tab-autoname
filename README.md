# herdr-tab-autoname

In the [herdr](https://herdr.dev) terminal user interface (TUI), a tab that you did not name shows only its number. herdr-app shows the coding agent's live terminal title instead, such as the Claude Code chat summary. herdr-tab-autoname brings that behavior to the TUI. It is a small Python script that renames tabs through the `herdr` command-line interface (CLI).

How it behaves:

- It renames a tab only when an agent runs in it, and only when the tab has no name or has the name that the script set.
- A name that you give a tab stays. The script never changes it again.
- When the agent exits, the tab keeps the last title.
- Names stop at 20 characters, with `…` at the end of a longer title.
- It works with the default herdr session only, not with `herdr --session <name>`.

## Requirements

- herdr 0.9.5 or later, on Linux with systemd
- `/usr/bin/python3` (the script uses the standard library only)
- `herdr` on the `PATH` of your systemd user manager. The service runs `herdr` by name. To see that `PATH`, run `systemctl --user show-environment`. If `herdr` is somewhere else, such as `~/.cargo/bin`, add an `Environment=PATH=...` line to the unit file.

## Install

1. Clone the repository:

   ```sh
   git clone https://github.com/prasetiady/herdr-tab-autoname.git
   cd herdr-tab-autoname
   ```

2. Check that the script works on your machine:

   ```sh
   ./herdr-tab-autoname --self-test
   ```

3. Create the install folders, if they do not exist:

   ```sh
   mkdir -p ~/.local/bin ~/.config/systemd/user
   ```

4. Link the script into your `PATH`:

   ```sh
   ln -s "$PWD/herdr-tab-autoname" ~/.local/bin/herdr-tab-autoname
   ```

5. Copy the systemd user unit:

   ```sh
   cp systemd/herdr-tab-autoname.service ~/.config/systemd/user/
   ```

6. Make systemd read the new unit:

   ```sh
   systemctl --user daemon-reload
   ```

7. Enable and start the service:

   ```sh
   systemctl --user enable --now herdr-tab-autoname
   ```

The service checks the tabs every 2 seconds. It waits when no herdr server is running, and it continues when you start `herdr` again.

## Use

To see which tabs the script would rename, without changing anything, run:

```sh
herdr-tab-autoname --once --dry-run
```

To give a tab back to the script after you named it, rename the tab to its position number. For example, rename the second tab in a workspace to `2`.

To read the service log, run:

```sh
journalctl --user -u herdr-tab-autoname
```

## Uninstall

```sh
systemctl --user disable --now herdr-tab-autoname
rm ~/.config/systemd/user/herdr-tab-autoname.service ~/.local/bin/herdr-tab-autoname
rm -r ~/.local/state/herdr-tab-autoname
```

The names that the script set stay on their tabs until you rename those tabs.

## How it works

Each pass reads `herdr api snapshot`, which lists the tabs, the agents, and each agent's terminal title. For each tab that has an agent, the script makes a name from the title of the focused agent pane. It removes known prefixes such as `OC | ` and skips titles that are a path, that contain `@` (such as `user@host`), or that are only the agent's name. The script stores the names that it set in `~/.local/state/herdr-tab-autoname/state.json`. That file is how it knows which names are its own.

For the design and the checks it passed, see [the implementation plan](docs/plan.md).
