#!/bin/sh
# Install, update, or remove herdr-tab-autoname for the current user.
#
# Install or update:
#   curl -fsSL https://raw.githubusercontent.com/prasetiady/herdr-tab-autoname/main/install.sh | sh
# Remove:
#   curl -fsSL https://raw.githubusercontent.com/prasetiady/herdr-tab-autoname/main/install.sh | sh -s -- --uninstall
#
# The script downloads the prebuilt binary for this CPU from the latest GitHub
# release, checks its SHA-256 checksum, installs it to ~/.local/bin, and runs it
# as a systemd user service. It never uses sudo.

set -eu

NAME="herdr-tab-autoname"
REPO="prasetiady/$NAME"
BASE_URL="${HERDR_TAB_AUTONAME_URL:-https://github.com/$REPO/releases/latest/download}"
BIN_DIR="$HOME/.local/bin"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
STATE_DIR="$HOME/.local/state/$NAME"

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "$1 is required but was not found"; }

uninstall() {
	need systemctl
	systemctl --user disable --now "$NAME" >/dev/null 2>&1 || true
	rm -f "$UNIT_DIR/$NAME.service" "$BIN_DIR/$NAME"
	rm -rf "$STATE_DIR"
	systemctl --user daemon-reload
	say "Removed $NAME. Tabs keep the names that it set."
}

install() {
	[ "$(uname -s)" = Linux ] || die "$NAME runs on Linux only"
	case "$(uname -m)" in
		x86_64 | amd64) arch=x86_64 ;;
		aarch64 | arm64) arch=aarch64 ;;
		*) die "no prebuilt binary for $(uname -m). To build from source, see https://github.com/$REPO#build-from-source" ;;
	esac
	need curl
	need sha256sum
	need systemctl
	systemctl --user show-environment >/dev/null 2>&1 || die "no systemd user manager is running for $(id -un)"

	tmp="$(mktemp -d)"
	trap 'rm -rf "$tmp"' EXIT
	asset="$NAME-$arch-linux"
	for file in "$asset" "$asset.sha256" "$NAME.service" "$NAME.service.sha256"; do
		curl -fsSL --proto '=https,file' --proto-redir '=https' -o "$tmp/$file" "$BASE_URL/$file" || die "cannot download $BASE_URL/$file"
	done
	(cd "$tmp" && sha256sum --check --quiet "$asset.sha256" "$NAME.service.sha256") || die "checksum mismatch; nothing was installed"

	mkdir -p "$BIN_DIR" "$UNIT_DIR"
	cp "$tmp/$asset" "$BIN_DIR/$NAME.new"
	chmod 755 "$BIN_DIR/$NAME.new"
	mv -f "$BIN_DIR/$NAME.new" "$BIN_DIR/$NAME"
	cp "$tmp/$NAME.service" "$UNIT_DIR/$NAME.service"
	systemctl --user daemon-reload
	systemctl --user enable "$NAME" >/dev/null 2>&1 || die "cannot enable the $NAME service; run: systemctl --user enable $NAME"
	systemctl --user restart "$NAME"

	say "Installed $("$BIN_DIR/$NAME" --version) and started the $NAME service."
	command -v herdr >/dev/null 2>&1 || say "herdr is not on your PATH. Tabs get names once a herdr server runs."
	say "To read its log, run: journalctl --user -u $NAME"
}

case "${1:-}" in
	"") install ;;
	--uninstall) uninstall ;;
	*) die "unknown option: $1 (use no option to install, or --uninstall)" ;;
esac
