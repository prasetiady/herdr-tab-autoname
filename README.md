# herdr-tab-autoname

In the [herdr](https://herdr.dev) TUI, a tab that you did not name shows only its number. herdr-app shows the coding agent's live terminal title instead, such as the Claude Code chat summary. herdr-tab-autoname brings that behavior to the TUI. It is a small background script that renames tabs through the `herdr` CLI.

The script renames a tab only when the tab has no name, or when the script set the current name. A name that you give a tab stays.

## Status

The design is under review. The script is not written yet. To read the design, see [the implementation plan](docs/plan.md).
