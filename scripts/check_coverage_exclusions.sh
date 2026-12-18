#!/usr/bin/env bash
# Every coverage(off) in the code must be listed, with its reason, in docs/coverage-exclusions.md (plan §5.3).
set -euo pipefail
cd "$(dirname "$0")/.."
fail=0
while IFS=: read -r file line _; do
  grep -qF "\`$file\`" docs/coverage-exclusions.md || { echo "unlisted coverage exclusion: $file:$line" >&2; fail=1; }
done < <(grep -rn --include='*.rs' 'coverage(off)' crates fuzz/fuzz_targets 2>/dev/null || true)
listed=$(grep -c '^| `' docs/coverage-exclusions.md || true)
found=$(grep -rl --include='*.rs' 'coverage(off)' crates fuzz/fuzz_targets 2>/dev/null | wc -l | tr -d ' ')
[[ "$listed" == "$found" ]] || { echo "docs/coverage-exclusions.md lists $listed files, the code has $found" >&2; fail=1; }
[[ $fail == 0 ]] && echo "ok: $found coverage exclusion(s), all listed"
exit $fail
