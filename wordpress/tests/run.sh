#!/usr/bin/env bash
# Tests the plugin on a real WordPress with a throwaway database.
# Needs PHP with mysqli and gd, git, and a MySQL or MariaDB account that may
# create databases: DB_HOST (127.0.0.1:3306), DB_USER (root), DB_PASSWORD.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
version="${WP_VERSION:-7.2}"
port="${PORT:-8091}"
export DB_HOST="${DB_HOST:-127.0.0.1:3306}" DB_USER="${DB_USER:-root}" DB_PASSWORD="${DB_PASSWORD:-}"
export DB_NAME="kdx_test_$$" SITE="http://localhost:$port"

work="$(mktemp -d)"
server=
cleanup() {
	[ -n "$server" ] && kill "$server" 2>/dev/null
	php "$here/database.php" drop || true
	rm -rf "$work"
}
trap cleanup EXIT

if [ -n "${WP_SOURCE:-}" ]; then
	cp -r "$WP_SOURCE" "$work/site"
else
	git -c advice.detachedHead=false clone -q --depth 1 --branch "$version" https://github.com/WordPress/WordPress "$work/site"
fi
php "$here/database.php" create
cp "$here/wp-config.php" "$work/site/"
mkdir -p "$work/site/wp-content/mu-plugins"
cp "$here/theme.php" "$work/site/wp-content/mu-plugins/"
rm -rf "$work/site/wp-content/plugins/komikdex-uploader" "$work/site/wp-content/uploads"
cp -r "$here/../komikdex-uploader" "$work/site/wp-content/plugins/"
export WP_DIR="$work/site"
php "$here/install.php"
PHP_CLI_SERVER_WORKERS=6 php -d post_max_size=1M -S "localhost:$port" -t "$WP_DIR" >"$work/server.log" 2>&1 &
server=$!
php "$here/api.php" || { grep -v "Accepted\|Closing" "$work/server.log" | tail -30; exit 1; }
if grep "komikdex-uploader" "$WP_DIR/wp-content/debug.log" 2>/dev/null; then
	echo "The plugin caused PHP messages."
	exit 1
fi
