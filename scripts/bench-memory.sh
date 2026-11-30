#!/bin/bash
# Sample a running process's memory and CPU while you exercise an app state.
# Used for the Tauri-vs-native A/B in .agent/tasks/native-slint-migration.md.
#
#   scripts/bench-memory.sh --pid <PID> [--label idle] [--seconds 10] [--interval 0.5]
#   scripts/bench-memory.sh --name "Luno Desktop" --label scroll
#
# Reports sampled RSS (min/avg/max) and CPU%. "Peak" is the maximum sampled
# RSS, not kernel high-water: sample during the state you care about and keep
# the window short. macOS: `footprint -p <pid>` is printed when available for
# a phys_footprint cross-check. Linux: RSS comes from /proc/<pid>/status.
set -euo pipefail

pid=""
name=""
label="sample"
seconds=10
interval=0.5

while [[ $# -gt 0 ]]; do
  case "$1" in
    --pid) pid="${2:-}"; shift 2 ;;
    --name) name="${2:-}"; shift 2 ;;
    --label) label="${2:-}"; shift 2 ;;
    --seconds) seconds="${2:-}"; shift 2 ;;
    --interval) interval="${2:-}"; shift 2 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ -z "$pid" && -n "$name" ]]; then
  pid="$(pgrep -f "$name" | head -1 || true)"
fi
if [[ -z "$pid" ]]; then
  echo "usage: $0 --pid <pid> | --name <process substring>" >&2
  exit 2
fi
if ! kill -0 "$pid" 2>/dev/null; then
  echo "process $pid is not running" >&2
  exit 1
fi

rss_kb() {
  if [[ -r "/proc/$pid/status" ]]; then
    awk '/^VmRSS:/ { print $2 }' "/proc/$pid/status"
  else
    ps -o rss= -p "$pid" 2>/dev/null | tr -d ' '
  fi
}

cpu_pct() {
  ps -o %cpu= -p "$pid" 2>/dev/null | tr -d ' '
}

samples_rss=""
samples_cpu=""
deadline=$(( $(date +%s) + seconds ))
while [[ $(date +%s) -lt $deadline ]]; do
  r="$(rss_kb || true)"
  c="$(cpu_pct || true)"
  [[ -n "$r" ]] && samples_rss+="$r "
  [[ -n "$c" ]] && samples_cpu+="$c "
  sleep "$interval"
done

if [[ -z "$samples_rss" ]]; then
  echo "no samples collected for pid $pid" >&2
  exit 1
fi

printf '%s\n' "$samples_rss" | tr ' ' '\n' | awk -v label="$label" '
  NF { n++; sum += $1; if (min == "" || $1 < min) min = $1; if ($1 > max) max = $1 }
  END { printf "%-12s samples=%-4d rss_mb min=%.1f avg=%.1f max=%.1f\n", label, n, min/1024, sum/n/1024, max/1024 }'
if [[ -n "$samples_cpu" ]]; then
  printf '%s\n' "$samples_cpu" | tr ' ' '\n' | awk -v label="$label" '
    NF { n++; sum += $1; if ($1 > max) max = $1 }
    END { printf "%-12s cpu_pct avg=%.1f max=%.1f\n", label, sum/n, max }'
fi

if command -v footprint >/dev/null 2>&1; then
  footprint -p "$pid" 2>/dev/null | tail -3 || true
fi
