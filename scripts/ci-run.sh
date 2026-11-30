#!/bin/bash
# Runs a CI command, streams its output, and republishes failure details as
# check annotations. Public repositories do not expose job logs through the
# API without admin rights, but annotations are public — this keeps a red build
# diagnosable from outside the repository settings.
set -o pipefail
log="$(mktemp)"
"$@" 2>&1 | tee "$log"
status=${PIPESTATUS[0]}
if [ "$status" -ne 0 ]; then
  echo "::error::step failed: $*"
  grep -m 4 -E '^(error(\[|:)|error:)' "$log" | while IFS= read -r line; do
    printf '::error::%s\n' "$line"
  done
  tail -n 8 "$log" | while IFS= read -r line; do
    printf '::error::%s\n' "$line"
  done
fi
rm -f "$log"
exit "$status"
