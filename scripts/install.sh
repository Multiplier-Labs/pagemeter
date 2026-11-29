#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Install Pagemeter from a GitHub release (Linux, x86_64 or aarch64).
#
#   curl -fsSL https://pagemeter.org/install.sh | sh
#   curl -fsSL https://pagemeter.org/install.sh | sudo sh -s -- --systemd --url https://stats.example.com
#
# It downloads the static binary for this machine, checks its SHA-256
# checksum and installs it to /usr/local/bin (or --bin-dir). With
# --systemd it also creates the `pagemeter` system user and installs the
# hardened unit from the same release, listening on 127.0.0.1:8080 for a
# reverse proxy. Running it again upgrades the binary and restarts the
# service. See docs/deployment.md.

set -eu

# Everything runs from main, called on the last line, so a download cut off
# part-way runs nothing.
main() {

REPO="Multiplier-Labs/pagemeter"
VERSION=""
BIN_DIR="/usr/local/bin"
SYSTEMD=0
URL=""
LISTEN=""

say() { printf 'pagemeter-install: %s\n' "$*" >&2; }
die() { say "error: $*"; exit 1; }

usage() {
	cat <<'EOF'
Install Pagemeter from a GitHub release.

Usage: install.sh [options]

  --version X.Y.Z   install this version (default: the latest release)
  --bin-dir DIR     where to put the binary (default: /usr/local/bin)
  --systemd         also create the pagemeter user and install, enable and
                    start the systemd service (needs root)
  --url URL         the instance's public URL, for links in emails
                    (with --systemd; sets PAGEMETER_URL)
  --listen ADDR     address to listen on (with --systemd; default
                    127.0.0.1:8080)
  -h, --help        show this help
EOF
}

while [ $# -gt 0 ]; do
	case "$1" in
	--version) [ $# -ge 2 ] || die "--version needs a value"; VERSION="${2#v}"; shift 2 ;;
	--bin-dir) [ $# -ge 2 ] || die "--bin-dir needs a value"; BIN_DIR="$2"; shift 2 ;;
	--systemd) SYSTEMD=1; shift ;;
	--url) [ $# -ge 2 ] || die "--url needs a value"; URL="$2"; shift 2 ;;
	--listen) [ $# -ge 2 ] || die "--listen needs a value"; LISTEN="$2"; shift 2 ;;
	-h | --help) usage; exit 0 ;;
	*) usage >&2; die "unknown option: $1" ;;
	esac
done

# Values that end up in a systemd unit must not break out of their line
# (and `%` would be read as a systemd specifier).
for v in "$URL" "$LISTEN"; do
	case "$v" in
	*[!][A-Za-z0-9._:/@+=~-]*) die "unexpected characters in: $v" ;;
	esac
done
case "$BIN_DIR" in
/*) ;;
*) die "--bin-dir must be an absolute path" ;;
esac
case "$BIN_DIR" in
*[!A-Za-z0-9._/+-]*) die "unexpected characters in --bin-dir: $BIN_DIR" ;;
esac
if [ -n "$URL" ] || [ -n "$LISTEN" ]; then
	[ "$SYSTEMD" = 1 ] || die "--url and --listen go with --systemd"
fi

[ "$(uname -s)" = Linux ] || die "release binaries are for Linux; build from source elsewhere (see the README)"
case "$(uname -m)" in
x86_64 | amd64) ARCH=x86_64 ;;
aarch64 | arm64) ARCH=aarch64 ;;
*) die "no release binary for $(uname -m); build from source (see the README)" ;;
esac

if command -v curl >/dev/null 2>&1; then
	fetch() { curl -fsSL --proto '=https' --tlsv1.2 -o "$2" "$1"; }
	fetch_url() { curl -fsSL --proto '=https' --tlsv1.2 -o /dev/null -w '%{url_effective}' "$1"; }
elif command -v wget >/dev/null 2>&1; then
	# GNU wget can refuse to follow a redirect to plain HTTP; BusyBox's can't.
	WGET_HTTPS=""
	if wget --help 2>&1 | grep -q -- --https-only; then WGET_HTTPS="--https-only"; fi
	fetch() { wget -q $WGET_HTTPS -O "$2" "$1"; }
	fetch_url() { wget $WGET_HTTPS -S -O /dev/null "$1" 2>&1 | sed -n 's/^ *[Ll]ocation: *//p' | tail -n 1 | tr -d '\r'; }
else
	die "needs curl or wget"
fi
if command -v sha256sum >/dev/null 2>&1; then
	sha256() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
	sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
	die "needs sha256sum or shasum to check the download"
fi
command -v tar >/dev/null 2>&1 || die "needs tar"

if [ -z "$VERSION" ]; then
	latest="$(fetch_url "https://github.com/$REPO/releases/latest")" || die "can't reach GitHub"
	VERSION="${latest##*/tag/v}"
	case "$VERSION" in
	*/* | "") die "couldn't find the latest release (got: $latest)" ;;
	esac
fi
case "$VERSION" in
*[!0-9A-Za-z.+-]*) die "bad version: $VERSION" ;;
esac

NAME="pagemeter-$VERSION-linux-$ARCH"
BASE="https://github.com/$REPO/releases/download/v$VERSION"

if [ "$SYSTEMD" = 1 ]; then
	[ "$(id -u)" = 0 ] || die "--systemd needs root (pipe to 'sudo sh -s -- --systemd')"
	command -v systemctl >/dev/null 2>&1 || die "--systemd needs systemd"
fi
if [ ! -d "$BIN_DIR" ] || [ ! -w "$BIN_DIR" ]; then
	die "can't write to $BIN_DIR: run with sudo, or pass --bin-dir (for example --bin-dir \$HOME/.local/bin)"
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT INT TERM

say "downloading Pagemeter $VERSION for linux-$ARCH"
fetch "$BASE/$NAME.tar.gz" "$TMP/$NAME.tar.gz" || die "download failed: $BASE/$NAME.tar.gz"
fetch "$BASE/$NAME.tar.gz.sha256" "$TMP/$NAME.tar.gz.sha256" || die "download failed: $BASE/$NAME.tar.gz.sha256"

want="$(cut -d' ' -f1 "$TMP/$NAME.tar.gz.sha256")"
got="$(sha256 "$TMP/$NAME.tar.gz")"
[ -n "$want" ] && [ "$want" = "$got" ] || die "checksum mismatch for $NAME.tar.gz (expected $want, got $got)"
say "checksum OK ($got)"

tar -xzf "$TMP/$NAME.tar.gz" -C "$TMP"
[ -f "$TMP/$NAME/pagemeter" ] || die "the archive has no pagemeter binary"

# Replace atomically, so a running service keeps its old binary until restart.
cp "$TMP/$NAME/pagemeter" "$BIN_DIR/.pagemeter.new"
chmod 0755 "$BIN_DIR/.pagemeter.new"
mv -f "$BIN_DIR/.pagemeter.new" "$BIN_DIR/pagemeter"
say "installed $("$BIN_DIR/pagemeter" version 2>/dev/null || echo "pagemeter $VERSION") to $BIN_DIR/pagemeter"

UNIT=/etc/systemd/system/pagemeter.service

if [ "$SYSTEMD" = 0 ]; then
	if command -v systemctl >/dev/null 2>&1 && [ -f "$UNIT" ] && systemctl is-active --quiet pagemeter 2>/dev/null; then
		say "pagemeter.service is running: restart it to use the new binary (sudo systemctl restart pagemeter)"
	else
		cat >&2 <<EOF

Next:
  pagemeter serve --listen 127.0.0.1:8080
  then open http://127.0.0.1:8080/ and enter the setup token from the log.
  (Add --insecure-cookies for plain-HTTP testing.)

Or install it as a service:
  curl -fsSL https://pagemeter.org/install.sh | sudo sh -s -- --systemd --url https://stats.example.com
EOF
	fi
	exit 0
fi

if ! id pagemeter >/dev/null 2>&1; then
	nologin="$(command -v nologin || echo /usr/sbin/nologin)"
	useradd --system --home-dir /var/lib/pagemeter --shell "$nologin" pagemeter
	say "created the pagemeter system user"
fi

fresh=0
if [ ! -f "$UNIT" ]; then
	fresh=1
	if [ -f "$TMP/$NAME/pagemeter.service" ]; then
		# From the checksummed archive (newer releases ship it there).
		cp "$TMP/$NAME/pagemeter.service" "$TMP/pagemeter.service"
	else
		fetch "https://raw.githubusercontent.com/$REPO/v$VERSION/deploy/systemd/pagemeter.service" "$TMP/pagemeter.service" ||
			die "couldn't download the systemd unit"
	fi
	grep -q '^ExecStart=' "$TMP/pagemeter.service" || die "the systemd unit looks wrong"
	if [ "$BIN_DIR" != /usr/local/bin ]; then
		sed "s|^ExecStart=/usr/local/bin/pagemeter|ExecStart=$BIN_DIR/pagemeter|" "$TMP/pagemeter.service" >"$TMP/unit.tmp"
		mv "$TMP/unit.tmp" "$TMP/pagemeter.service"
	fi
	install -m 0644 "$TMP/pagemeter.service" "$UNIT"
	say "installed $UNIT"
else
	say "keeping the existing $UNIT"
fi

if [ -n "$URL" ] || [ -n "$LISTEN" ]; then
	mkdir -p /etc/systemd/system/pagemeter.service.d
	{
		echo "# Written by install.sh. Edit, then: systemctl daemon-reload && systemctl restart pagemeter"
		echo "[Service]"
		[ -z "$URL" ] || echo "Environment=PAGEMETER_URL=$URL"
		[ -z "$LISTEN" ] || echo "Environment=PAGEMETER_LISTEN=$LISTEN"
	} >/etc/systemd/system/pagemeter.service.d/install.conf
	say "wrote /etc/systemd/system/pagemeter.service.d/install.conf"
fi

systemctl daemon-reload
if [ "$fresh" = 1 ]; then
	systemctl enable --now pagemeter
	say "started pagemeter.service"
else
	systemctl restart pagemeter
	say "restarted pagemeter.service"
fi

if [ "$fresh" = 1 ]; then
	listen="${LISTEN:-127.0.0.1:8080}"
	cat >&2 <<EOF

Pagemeter is running on $listen. Next:
  1. Put a reverse proxy with HTTPS in front of it (Caddy, nginx):
     https://github.com/$REPO/blob/main/docs/deployment.md#behind-a-reverse-proxy
  2. Open the dashboard and enter the setup token, from
       sudo cat /var/lib/pagemeter/pagemeter.db.setup-token
     or the log (journalctl -u pagemeter).
EOF
	[ -n "$URL" ] || say "tip: set the public URL (for links in emails) with --url, or PAGEMETER_URL in a drop-in"
fi

}

main "$@"
