# herdr-tab-autoname

Names tabs in the [herdr](https://herdr.dev) terminal user interface after the coding agent's terminal title, as herdr-app does. Without it, an unnamed tab shows only its number.

- The program renames a tab only when an agent runs in it, and only when the tab name is a number (herdr shows an unnamed tab's position), the name of the folder that one of its panes is in, or a name that the program set. Other names that you give stay.
- A folder name counts as automatic because shell hooks, such as the one in Omarchy, name each new tab after its folder. Those hooks do not touch the tab while the program names it, and they continue after the program gives the folder name back.
- When the agent exits, the tab gets back the name it had before the program renamed it: the folder name that a shell hook set, or its position. If you renamed the tab while the agent ran, your name stays.
- Names stop at 24 characters.
- The program uses the default session only, not `herdr --session <name>`.

## Install

On Linux (x86_64 or aarch64) with systemd and herdr 0.9.5 or later, run:

```sh
curl -fsSL https://raw.githubusercontent.com/prasetiady/herdr-tab-autoname/main/install.sh | sh
```

The [install script](install.sh) downloads the binary for your CPU from the latest release, checks its SHA-256 checksum, and starts it as a systemd user service. It needs `curl` and `sha256sum`, and it never uses `sudo`. To update, run the same command again.

The program talks to the herdr server socket at `~/.config/herdr/herdr.sock`. To use another socket, set `HERDR_SOCKET_PATH` in the unit file.

### Build from source

With a Rust toolchain, run:

```sh
git clone https://github.com/prasetiady/herdr-tab-autoname.git
cd herdr-tab-autoname
cargo build --release --locked
mkdir -p ~/.local/bin ~/.config/systemd/user
install -m 755 target/release/herdr-tab-autoname ~/.local/bin/
cp systemd/herdr-tab-autoname.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now herdr-tab-autoname
```

## Use

- To preview renames, run `herdr-tab-autoname --once --dry-run`.
- To read the log, run `journalctl --user -u herdr-tab-autoname`.
- To give a tab back to the program, rename the tab to a number, such as its position.

## Uninstall

```sh
curl -fsSL https://raw.githubusercontent.com/prasetiady/herdr-tab-autoname/main/install.sh | sh -s -- --uninstall
```

Tabs keep the names that the program set.

## How it works

The program keeps one connection to the herdr socket (protocol 22) and sleeps until herdr sends an event: a terminal title change, or a tab that is created, closed, moved, or renamed. It then reads a snapshot and names each agent tab after the title of its focused agent pane, when the tab label is a number, a pane folder name, or the last name that the program set. With no changes it does not wake up at all. While no herdr server runs, it tries to connect every 30 seconds. The systemd unit runs it at idle CPU and disk priority. If herdr reports a socket protocol other than 22, the log says so and gives the update command. It removes prefixes such as `OC | `. It skips titles that are a path, that contain `@`, or that are only the agent's name. The file `~/.local/state/herdr-tab-autoname/state.json` records the names that the program set and the name that each tab had before. The program saves this file before it renames a tab, so the old name also comes back after a crash or a power cut.

## Release

To publish a release, bump `version` in `Cargo.toml`, commit, and push a tag such as `v0.3.0`. The [release workflow](.github/workflows/release.yml) tests the code, builds static binaries for x86_64 and aarch64, and publishes them with their checksums.

## License

[MIT](LICENSE)
