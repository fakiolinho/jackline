#!/usr/bin/env bash
# Create a fresh Laravel 13 app with laravel/ai and the quickstart agent/tools.
# Usage: setup.sh [DIR]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
dir="${1:-$here/.app}"
if [ ! -f "$dir/artisan" ]; then
  composer create-project --no-interaction --prefer-dist -q "laravel/laravel:13.*" "$dir"
fi
(cd "$dir" && composer require --no-interaction -q "laravel/ai:1.5.0")
mkdir -p "$dir/app/Ai/Agents" "$dir/app/Ai/Tools"
cp "$here"/app/Ai/Agents/*.php "$dir/app/Ai/Agents/"
cp "$here"/app/Ai/Tools/*.php "$dir/app/Ai/Tools/"
cp "$here"/routes/jackline.php "$dir/routes/jackline.php"
grep -q "routes/jackline.php" "$dir/routes/console.php" || echo "require __DIR__.'/jackline.php';" >> "$dir/routes/console.php"
echo "laravel quickstart ready: $dir"
