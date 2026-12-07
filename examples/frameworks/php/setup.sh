#!/usr/bin/env bash
# Build the Laravel app for the framework suite: a fresh Laravel skeleton,
# laravel/ai, and the agent, tools and `suite` command from this folder.
# Usage: setup.sh DIR [--latest]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
dir="$1"
laravel="13.*"; ai="1.5.0"
if [ "${2:-}" = "--latest" ]; then laravel="*"; ai="*"; fi
if [ ! -f "$dir/artisan" ]; then
  composer create-project --no-interaction --prefer-dist -q "laravel/laravel:$laravel" "$dir"
fi
(cd "$dir" && composer require --no-interaction -q "laravel/ai:$ai")
mkdir -p "$dir/app/Ai/Agents" "$dir/app/Ai/Tools"
cp "$here"/app/Ai/Agents/*.php "$dir/app/Ai/Agents/"
cp "$here"/app/Ai/Tools/*.php "$dir/app/Ai/Tools/"
cp "$here/routes/suite.php" "$dir/routes/suite.php"
grep -q "routes/suite.php" "$dir/routes/console.php" || echo "require __DIR__.'/suite.php';" >> "$dir/routes/console.php"
echo "laravel app ready: $dir"
