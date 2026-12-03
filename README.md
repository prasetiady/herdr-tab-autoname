# herdr-tab-autoname

Names tabs in the [herdr](https://herdr.dev) terminal user interface after the coding agent's terminal title, as herdr-app does. Without it, an unnamed tab shows only its number.

- The script renames a tab only when an agent runs in it, and only when the tab has no name or has a name that the script set. Names that you give stay.
- When the agent exits, the tab keeps the last title.
- Names stop at 20 characters.
- The script uses the default session only, not `herdr --session <name>`.

## Requirements

- Linux with systemd, herdr 0.9.5 or later, and `/usr/bin/python3`.
- `herdr` on the `PATH` of the systemd user manager. To check, run `systemctl --user show-environment`.

## Install

```sh
git clone https://github.com/prasetiady/herdr-tab-autoname.git
cd herdr-tab-autoname
./herdr-tab-autoname --self-test
mkdir -p ~/.local/bin ~/.config/systemd/user
ln -s "$PWD/herdr-tab-autoname" ~/.local/bin/
cp systemd/herdr-tab-autoname.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now herdr-tab-autoname
```

## Use

- To preview renames, run `herdr-tab-autoname --once --dry-run`.
- To read the log, run `journalctl --user -u herdr-tab-autoname`.
- To give a tab back to the script, rename the tab to its position, such as `2`.

## Uninstall

```sh
systemctl --user disable --now herdr-tab-autoname
rm ~/.config/systemd/user/herdr-tab-autoname.service ~/.local/bin/herdr-tab-autoname
rm -r ~/.local/state/herdr-tab-autoname
```

Tabs keep the names that the script set.

## How it works

Every 2 seconds, the script reads `herdr api snapshot` and names each agent tab after the title of its focused agent pane. It removes prefixes such as `OC | `. It skips titles that are a path, that contain `@`, or that are only the agent's name. The file `~/.local/state/herdr-tab-autoname/state.json` records the names that the script set. For the design, see [the implementation plan](docs/plan.md).
