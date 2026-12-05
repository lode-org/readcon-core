#!/usr/bin/env bash
# Pin consistency does not download an archive. A failed download is a
# failed byte check in cxx-wrap-fetch.sh. An older measured row is still
# checked.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
REAL_GIT="$(command -v git)"
fail=0

pass() { printf 'PASS %s\n' "$1"; }
bad() { printf 'FAIL %s\n' "$1" >&2; fail=1; }

set +e
pin_out="$(bash "${ROOT}/scripts/check_wrap_hash.sh" 2>&1)"
pin_status=$?
set -e
if [[ "$pin_status" -eq 0 ]] \
  && ! grep -q 'could not be downloaded' <<<"$pin_out" \
  && ! grep -q 'will upload' <<<"$pin_out" \
  && ! grep -q 'not published yet' <<<"$pin_out"; then
  pass "pin gate does not claim an archive digest"
else
  bad "pin gate does not claim an archive digest"
fi

fetch="$(cat "${ROOT}/scripts/cxx-wrap-fetch.sh")"
if grep -q 'could not be downloaded' <<<"$fetch" \
  && grep -q 'exit 1' <<<"$fetch" \
  && grep -q 'exit 2' <<<"$fetch"; then
  pass "a failed asset download is not a missing release"
else
  bad "a failed asset download is not a missing release"
fi

versions="${ROOT}/bench/h2h/versions.json"
versions_orig="$(mktemp)"
cp "$versions" "$versions_orig"
restore_versions() {
  cp "$versions_orig" "$versions"
}
trap restore_versions EXIT

tag_bin="$(mktemp -d)"
cat >"${tag_bin}/git" <<EOF
#!/usr/bin/env bash
if [[ "\${1:-}" == "rev-parse" && "\${2:-}" == "--verify" \
  && "\${3:-}" == 'refs/tags/v0.23.2^{commit}' ]]; then
  echo missing >&2
  exit 1
fi
exec $(printf '%q' "$REAL_GIT") "\$@"
EOF
chmod +x "${tag_bin}/git"
python3 - <<'PY'
import json
from pathlib import Path

path = Path("bench/h2h/versions.json")
payload = json.loads(path.read_text(encoding="utf-8"))
payload["record"] = "bench/h2h/does-not-exist.json"
path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
PY
set +e
older_out="$(PATH="${tag_bin}:${PATH}" bash "${ROOT}/scripts/check_version_sot.sh" 2>&1)"
older_status=$?
set -e
restore_versions
trap - EXIT
rm -rf "$tag_bin"
rm -f "$versions_orig"

if [[ "$older_status" -ne 0 ]] \
  && grep -q 'bench/h2h/does-not-exist.json' <<<"$older_out" \
  && grep -q 'absent' <<<"$older_out"; then
  pass "older row still checks its record file"
else
  bad "older row still checks its record file"
fi

if [[ "$fail" -ne 0 ]]; then
  printf 'develop_reds_rust_nits: FAILED\n' >&2
  exit 1
fi
printf 'develop_reds_rust_nits: all checks passed\n'
