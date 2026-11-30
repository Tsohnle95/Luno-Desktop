#!/bin/sh
# Startup/leak benchmark for the bundled yt-dlp one-file binary and the
# persistent worker. Optional: pass a search query to time one worker search.
#
# Usage: scripts/bench-ytdlp.sh [worker-entry] [search-query]
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cli=${LUNO_YTDLP_BIN:-$root/release-input/bin/yt-dlp}
worker=${1:-${LUNO_YTDLP_WORKER:-$root/src-tauri/resources/bin/luno-ytdlp-worker/luno-ytdlp-worker}}
query=${2:-}

time_cmd() {
  label=$1; shift
  # Three runs: first is cold, later runs reuse the OS validation/page caches.
  i=1
  while [ "$i" -le 3 ]; do
    start=$(perl -MTime::HiRes=time -e 'print time')
    "$@" >/dev/null 2>&1 || true
    end=$(perl -MTime::HiRes=time -e 'print time')
    printf '%s run%d: %.3fs\n' "$label" "$i" "$(perl -e "printf '%.3f', $end - $start")"
    i=$((i + 1))
  done
}

shared_mei() {
  find "${TMPDIR:-/tmp}" -maxdepth 1 -name '_MEI*' -type d 2>/dev/null | wc -l | tr -d ' '
}

echo "== yt-dlp one-file: $cli"
[ -x "$cli" ] && time_cmd "cli --version" "$cli" --version || echo "cli not present"
echo "shared _MEI dirs before: $(shared_mei)"
if [ -x "$worker" ]; then
  echo "== worker: $worker"
  time_cmd "worker --version" "$worker" --version
  echo "shared _MEI dirs after worker runs: $(shared_mei)"
  if [ -n "$query" ]; then
    start=$(perl -MTime::HiRes=time -e 'print time')
    printf '%s\n%s\n' "{\"id\":\"bench\",\"op\":\"search\",\"query\":\"$query\",\"limit\":5}" '{"op":"shutdown"}' | "$worker" 2>/dev/null | tail -1
    end=$(perl -MTime::HiRes=time -e 'print time')
    printf 'worker search (includes start): %.3fs\n' "$(perl -e "printf '%.3f', $end - $start")"
  fi
else
  echo "worker not present: $worker"
fi
