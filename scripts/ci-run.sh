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
  python3 - "$log" <<'PY'
import re
import sys

text = re.sub(r"\x1b\[[0-9;]*m", "", open(sys.argv[1], errors="replace").read())
lines = text.splitlines()
emitted = 0
for index, line in enumerate(lines):
    if emitted >= 6:
        break
    if re.match(r"^error(\[|:|\s)", line):
        emitted += 1
        print(f"::error::{line}")
        for following in lines[index + 1:index + 8]:
            if re.match(r"^error(\[|:|\s)", following):
                break
            print(f"::error::{following}")
# A failing test suite exits non-zero without an `error` line; surface the
# names and panics too.
for line in lines:
    if re.match(r"^(---- .* stdout ----|failures:|test result: FAILED|thread .* panicked)", line):
        print(f"::error::{line}")
PY
fi
rm -f "$log"
exit "$status"
