#!/usr/bin/env bash
# Run the nightly.yml publish job in a sandbox on Linux, with dummy artifacts
# and a realistic fake gh, to verify the release/cask logic end to end.
set -euo pipefail

cd "$(dirname "$0")/.."

work=$(mktemp -d "${TMPDIR:-/tmp}/pitex-nightly-publish.XXXXXX")
trap 'rm -rf -- "$work"' EXIT

export PITEX_TEST_DIR="$work"
export PITEX_GH_LOG="$work/gh.log"
export VERSION="1.0.2-nightly.202610060000"
export SHA="abcdef1234567890abcdef1234567890abcdef12"
export GITHUB_REPOSITORY="jaehwan-2ee/pitex"
export GH_TOKEN="fake-token"
export HOMEBREW_TAP_TOKEN="fake-cask-token"
export RUNNER_TEMP="$work/tmp"

mkdir -p "$work/bin" "$work/dist" "$work/Tools" "$work/Casks" "$work/tmp"

# Dummy installer script (content does not matter for this check)
cat > "$work/Tools/install-deb.sh" <<'EOF'
#!/bin/sh
echo install-pitex-deb.sh
EOF
chmod +x "$work/Tools/install-deb.sh"

# Dummy artifacts
for a in \
  "Pitex-Nightly-${VERSION}-macos-arm64.dmg" \
  "Pitex-Nightly-${VERSION}-ubuntu24.04-amd64.deb" \
  "Pitex-Nightly-${VERSION}-ubuntu22.04-amd64.deb" \
  "Pitex-Nightly-${VERSION}-windows-amd64.zip" \
  "Pitex-Nightly-${VERSION}-windows-amd64-setup.exe"; do
  echo "artifact $a" > "$work/dist/$a"
done

# Existing-cask fixture for the "existing cask" test
cat > "$work/pitex-nightly-existing.rb" <<'EOF'
cask "pitex@nightly" do
  version "0.0.0-old"
  sha256 "OLD_SHA256"
  url "https://github.com/jaehwan-2ee/pitex/releases/download/nightly/Pitex-Nightly-#{version}-macos-arm64.dmg"
  name "Pitex Nightly"
  desc "Native LaTeX environment"
  homepage "https://github.com/jaehwan-2ee/pitex"
  depends_on arch: :arm64
  depends_on macos: :sequoia
  app "Pitex Nightly.app"
  zap trash: [
    "~/Library/Application Support/Pitex Nightly",
    "~/Library/Caches/Pitex Nightly",
    "~/Library/Caches/app.pitex.desktop.nightly",
    "~/Library/Preferences/app.pitex.desktop.nightly.plist",
  ]
end
EOF

NOT_FOUND_404='{"message":"Not Found","documentation_url":"https://docs.github.com/rest/reference/repos","status":"404"}'

cat > "$work/bin/gh" <<'EOF'
#!/usr/bin/env bash
echo "$@" >> "$PITEX_GH_LOG"
mode=${PITEX_NIGHTLY_TEST_MODE:-new}
cmd="$*"

if [ "$cmd" = "release view nightly" ]; then
  if [ "$mode" = "existing" ]; then
    exit 0
  else
    echo "$NOT_FOUND_404"
    exit 1
  fi
fi

if [ "$cmd" = "release view nightly --json assets -q .assets[].name" ]; then
  if [ "${FAIL_LISTING:-}" = "yes" ]; then
    exit 22
  fi
  if [ "$mode" = "existing" ]; then
    echo "Pitex-Nightly-${VERSION}-macos-arm64.dmg"
    echo "Pitex-Nightly-0.0.0-old-macos-arm64.dmg"
    echo "stale-old-asset.exe"
    echo "nightly.json"
    echo "SHA256SUMS"
    echo "install-pitex-deb.sh"
  fi
  exit 0
fi

if [[ "$cmd" == "release download nightly "*SHA256SUMS* ]]; then
  out=""
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --output|-O) out="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  [ -n "$out" ] || { echo "ERROR: missing --output" >&2; exit 1; }
  if [ "${CONFLICT_PREV_SUMS:-}" = "yes" ]; then
    printf '%s  %s\n' \
      "0000000000000000000000000000000000000000000000000000000000000000" "Pitex-Nightly-${VERSION}-macos-arm64.dmg" \
      > "$out"
  else
    printf '%s  %s\n' \
      "1111111111111111111111111111111111111111111111111111111111111111" "Pitex-Nightly-0.0.0-old-macos-arm64.dmg" \
      "2222222222222222222222222222222222222222222222222222222222222222" "Pitex-Nightly-0.0.0-old-ubuntu24.04-amd64.deb" \
      "3333333333333333333333333333333333333333333333333333333333333333" "install-pitex-deb.sh" \
      > "$out"
  fi
  exit 0
fi

if [[ "$cmd" == "release upload nightly "*SHA256SUMS* && "${FAIL_SUMS:-}" = "yes" ]]; then
  exit 22
fi

if [[ "$cmd" == "release upload nightly "*nightly.json* && "${FAIL_MANIFEST:-}" = "yes" ]]; then
  exit 22
fi

if [[ "$cmd" == "release upload nightly "*SHA256SUMS* ]]; then
  for arg in "$@"; do
    if [[ "$arg" == *SHA256SUMS && -f "$arg" ]]; then
      cp -f "$arg" "$PITEX_TEST_DIR/live-SHA256SUMS"
    fi
  done
  exit 0
fi

if [[ "$cmd" == "release create nightly"* || "$cmd" == "release edit nightly"* || "$cmd" == "release upload nightly"* || "$cmd" == "release delete-asset nightly"* ]]; then
  exit 0
fi

if [[ "$cmd" == *"git/ref/tags/nightly"* ]]; then
  if [ "$mode" = "existing" ]; then
    echo '{"object":{"sha":"OLD_TAG_SHA"}}'
    exit 0
  else
    echo "$NOT_FOUND_404"
    exit 1
  fi
fi

if [[ "$cmd" == *"git/refs/tags/nightly"* && "$cmd" == *"-X PATCH"* ]]; then
  # PATCH must use typed boolean -F, never raw string -f force=...
  if [[ "$cmd" == *"-f force="* ]]; then
    echo "ERROR: PATCH force must use -F, not -f" >&2
    exit 1
  fi
  if [[ "$cmd" != *"-F force=true"* ]]; then
    echo "ERROR: PATCH missing -F force=true" >&2
    exit 1
  fi
  exit 0
fi

if [[ "$cmd" == *"git/refs"* && "$cmd" == *"-X POST"* ]]; then
  exit 0
fi

if [[ "$cmd" == *"homebrew-tap/contents/Casks/pitex@nightly.rb"* && "$cmd" == *"-q .sha"* ]]; then
  if [ "$mode" = "existing" ]; then
    echo "1111111111111111111111111111111111111111"
    exit 0
  else
    echo "$NOT_FOUND_404"
    exit 1
  fi
fi

if [[ "$cmd" == *"homebrew-tap/contents/Casks/pitex@nightly.rb"* && "$cmd" == *"-q .content"* ]]; then
  if [ "$mode" = "existing" ]; then
    base64 -w0 "$PITEX_TEST_DIR/pitex-nightly-existing.rb"
    exit 0
  else
    echo "$NOT_FOUND_404"
    exit 1
  fi
fi

if [[ "$cmd" == *"homebrew-tap/contents/Casks/pitex@nightly.rb"* && "$cmd" == *"-X PUT"* ]]; then
  if [ "${FAIL_CASK:-}" = "yes" ]; then
    exit 22
  fi
  for arg in "$@"; do
    case "$arg" in
      content=*)
        content="${arg#content=}"
        printf '%s' "$content" | base64 -d > "$PITEX_TEST_DIR/Casks/pitex@nightly.rb"
        ;;
    esac
  done
  exit 0
fi

echo '{}'
exit 0
EOF
chmod +x "$work/bin/gh"
export PATH="$work/bin:$PATH"

# Extract publish job run blocks from nightly.yml and verify cleanup step placement.
ruby -ryaml -e '
  data = YAML.load_file(".github/workflows/nightly.yml")
  steps = data["jobs"]["publish"]["steps"]
  cask_idx = steps.index { |s| s["run"].to_s.include?("pitex@nightly.rb") }
  delete_idx = steps.index { |s| s["run"].to_s.include?("release delete-asset") }
  abort "FAIL: missing cask or delete-asset step in publish job" unless cask_idx && delete_idx
  abort "FAIL: delete-asset step must run after Homebrew cask step" unless delete_idx > cask_idx
  delete_if = steps[delete_idx]["if"]
  unless delete_if.nil? || delete_if == "success()"
    abort "FAIL: delete-asset step if must be unset or success(), got #{delete_if.inspect}"
  end
  steps.each_with_index do |step, idx|
    next unless step["run"]
    body = step["run"]
    if step["if"] == "env.HOMEBREW_TAP_TOKEN != \x27\x27"
      body = "if [ -n \"${HOMEBREW_TAP_TOKEN:-}\" ]; then\n#{body}\nfi\n"
    end
    path = File.join(ENV["PITEX_TEST_DIR"], sprintf("run-%02d.sh", idx))
    File.write(path, "#!/usr/bin/env bash\nset -euo pipefail\n" + body)
    File.chmod(0755, path)
  end
'

run_mode() {
  local mode="$1"
  local prev_sha="$2"
  export PITEX_NIGHTLY_TEST_MODE="$mode"
  export PREV_SHA="$prev_sha"
  rm -f "$work/dist/install-pitex-deb.sh" "$work/dist/SHA256SUMS" "$work/dist/nightly.json" \
        "$work/Casks/pitex@nightly.rb" "$work/tmp/nightly-notes.md" \
        "$work/tmp/prev-SHA256SUMS" "$work/tmp/SHA256SUMS" "$work/live-SHA256SUMS"
  > "$PITEX_GH_LOG"
  for script in "$work"/run-*.sh; do
    (cd "$work" && bash "$script") || return $?
  done
}

assert_contains() {
  local file="$1"
  local needle="$2"
  local msg="$3"
  grep -qF -- "$needle" "$file" || { echo "FAIL: $msg" >&2; exit 1; }
}

assert_count() {
  local file="$1"
  local needle="$2"
  local expected="$3"
  local msg="$4"
  local got
  got=$(grep -cF -- "$needle" "$file" || true)
  [ "$got" -eq "$expected" ] || { echo "FAIL: $msg (expected $expected, got $got)" >&2; exit 1; }
}

no_forbidden_output() {
  if grep -rE 'Not Found|"message"' "$work/dist" "$work/tmp" >/dev/null 2>&1; then
    echo "FAIL: found 404/error text in dist or notes" >&2
    exit 1
  fi
}

check_common() {
  # SHA256SUMS lists every artifact plus the installer script
  assert_contains "$work/dist/SHA256SUMS" "install-pitex-deb.sh" "SHA256SUMS missing installer"
  for a in \
    "Pitex-Nightly-${VERSION}-macos-arm64.dmg" \
    "Pitex-Nightly-${VERSION}-ubuntu24.04-amd64.deb" \
    "Pitex-Nightly-${VERSION}-ubuntu22.04-amd64.deb" \
    "Pitex-Nightly-${VERSION}-windows-amd64.zip" \
    "Pitex-Nightly-${VERSION}-windows-amd64-setup.exe"; do
    assert_contains "$work/dist/SHA256SUMS" "$a" "SHA256SUMS missing $a"
  done

  # nightly.json has version and commit
  [ "$(jq -r .version "$work/dist/nightly.json")" = "$VERSION" ] || { echo "FAIL: nightly.json version" >&2; exit 1; }
  [ "$(jq -r .commit "$work/dist/nightly.json")" = "$SHA" ] || { echo "FAIL: nightly.json commit" >&2; exit 1; }

  # notes live outside dist and never contain 404/error text
  [ -f "$work/tmp/nightly-notes.md" ] || { echo "FAIL: nightly-notes.md missing" >&2; exit 1; }
  no_forbidden_output

  # nightly-notes.md is not uploaded as part of dist/*
  if grep "release upload" "$PITEX_GH_LOG" | grep -qF "nightly-notes.md"; then
    echo "FAIL: nightly-notes.md was uploaded with dist assets" >&2
    exit 1
  fi

  # tag moved via the git/refs API (POST for new, PATCH for existing)
  if [ "$PITEX_NIGHTLY_TEST_MODE" = "existing" ]; then
    assert_contains "$PITEX_GH_LOG" "git/refs/tags/nightly" "tag PATCH"
    assert_contains "$PITEX_GH_LOG" "-F force=true" "PATCH uses typed -F force=true"
  else
    assert_contains "$PITEX_GH_LOG" "git/refs" "tag POST"
  fi
  if grep -qF -- "-f force=true" "$PITEX_GH_LOG"; then
    echo "FAIL: found raw string -f force=true in gh log" >&2
    exit 1
  fi

  # Upload order: versioned installers -> transitional SHA256SUMS -> nightly.json -> install-pitex-deb.sh -> cleanup -> final SHA256SUMS.
  local installers_line first_sums_line last_sums_line manifest_line installer_sh_line delete_line
  installers_line=$(grep -n "release upload.*Pitex-Nightly-" "$PITEX_GH_LOG" | head -1 | cut -d: -f1 || true)
  first_sums_line=$(grep -n "release upload.*SHA256SUMS" "$PITEX_GH_LOG" | head -1 | cut -d: -f1 || true)
  last_sums_line=$(grep -n "release upload.*SHA256SUMS" "$PITEX_GH_LOG" | tail -1 | cut -d: -f1 || true)
  manifest_line=$(grep -n "release upload.*nightly.json" "$PITEX_GH_LOG" | head -1 | cut -d: -f1 || true)
  installer_sh_line=$(grep -n "release upload.*install-pitex-deb.sh" "$PITEX_GH_LOG" | head -1 | cut -d: -f1 || true)
  delete_line=$(grep -n "release delete-asset" "$PITEX_GH_LOG" | head -1 | cut -d: -f1 || true)
  delete_line=${delete_line:-9999}
  [ -n "$installers_line" ] || { echo "FAIL: missing versioned installer upload" >&2; exit 1; }
  [ -n "$first_sums_line" ] || { echo "FAIL: missing SHA256SUMS upload" >&2; exit 1; }
  [ -n "$manifest_line" ] || { echo "FAIL: missing nightly.json upload" >&2; exit 1; }
  [ -n "$installer_sh_line" ] || { echo "FAIL: missing install-pitex-deb.sh upload" >&2; exit 1; }
  [ "$installers_line" -lt "$first_sums_line" ] || { echo "FAIL: versioned installers not uploaded before SHA256SUMS" >&2; exit 1; }
  [ "$first_sums_line" -lt "$manifest_line" ] || { echo "FAIL: SHA256SUMS not uploaded before nightly.json" >&2; exit 1; }
  [ "$manifest_line" -lt "$installer_sh_line" ] || { echo "FAIL: install-pitex-deb.sh clobbered before nightly.json upload" >&2; exit 1; }
  if [ "$delete_line" -lt 9999 ]; then
    [ "$installer_sh_line" -lt "$delete_line" ] || { echo "FAIL: delete-asset ran before install-pitex-deb.sh upload" >&2; exit 1; }
    [ "$delete_line" -lt "$last_sums_line" ] || { echo "FAIL: final SHA256SUMS not uploaded after delete-asset" >&2; exit 1; }
  fi
  # Final live SHA256SUMS matches dist/SHA256SUMS (only current release assets).
  cmp -s "$work/live-SHA256SUMS" "$work/dist/SHA256SUMS" || { echo "FAIL: final live SHA256SUMS does not match dist/SHA256SUMS" >&2; exit 1; }

  # When HOMEBREW_TAP_TOKEN is set, cask PUT happens before any delete-asset and writes a valid cask.
  if [ -n "${HOMEBREW_TAP_TOKEN:-}" ]; then
    local cask_put_line
    cask_put_line=$(grep -n -- "-X PUT" "$PITEX_GH_LOG" | grep -F "pitex@nightly.rb" | head -1 | cut -d: -f1 || true)
    [ -n "$cask_put_line" ] || { echo "FAIL: missing cask PUT" >&2; exit 1; }
    [ "$cask_put_line" -lt "$delete_line" ] || { echo "FAIL: old assets deleted before Homebrew cask update" >&2; exit 1; }
    assert_contains "$PITEX_GH_LOG" "homebrew-tap/contents/Casks/pitex@nightly.rb" "cask API call"
    ruby -c "$work/Casks/pitex@nightly.rb" >/dev/null || { echo "FAIL: cask ruby syntax" >&2; exit 1; }
    assert_contains "$work/Casks/pitex@nightly.rb" "version \"${VERSION}\"" "cask version"
    assert_contains "$work/Casks/pitex@nightly.rb" "app \"Pitex Nightly.app\"" "cask app"
    assert_contains "$work/Casks/pitex@nightly.rb" "Pitex-Nightly-#{version}-macos-arm64.dmg" "cask url template"
    if grep -qE 'VERSION_PLACEHOLDER|SHA256_PLACEHOLDER' "$work/Casks/pitex@nightly.rb"; then
      echo "FAIL: cask contains placeholders" >&2; exit 1
    fi
  fi
}

echo "=== new release / new cask ==="
run_mode new ""
check_common
assert_count "$PITEX_GH_LOG" "release create nightly" 1 "release create"
assert_count "$PITEX_GH_LOG" "release delete-asset" 0 "no delete in new mode"

# First-run cask PUT must not include a sha field (creating a new file).
put_line=$(grep -F -- "-X PUT" "$PITEX_GH_LOG" | grep -F -- "pitex@nightly.rb" || true)
[ -n "$put_line" ] || { echo "FAIL: no cask PUT" >&2; exit 1; }
if grep -qF -- "-f sha=" <<<"$put_line"; then
  echo "FAIL: new cask PUT should not set sha" >&2
  exit 1
fi

# No previous nightly means no compare link in notes
if grep -qF "compare/" "$work/tmp/nightly-notes.md"; then
  echo "FAIL: new release notes should not have a compare link" >&2
  exit 1
fi

echo "=== existing release / existing cask ==="
run_mode existing "1111111111111111111111111111111111111111"
check_common
assert_count "$PITEX_GH_LOG" "release edit nightly" 1 "release edit"
assert_count "$PITEX_GH_LOG" "release delete-asset nightly Pitex-Nightly-0.0.0-old-macos-arm64.dmg" 1 "old DMG deleted after cask update"
assert_count "$PITEX_GH_LOG" "release delete-asset nightly stale-old-asset.exe" 1 "stale asset deleted"
assert_count "$PITEX_GH_LOG" "release delete-asset" 2 "only the two superseded assets deleted"
assert_contains "$work/tmp/nightly-notes.md" "https://github.com/${GITHUB_REPOSITORY}/compare/1111111111111111111111111111111111111111...${SHA}" "notes compare link"

# Existing-cask PUT must include the current blob sha
put_line=$(grep -F -- "-X PUT" "$PITEX_GH_LOG" | grep -F -- "pitex@nightly.rb" || true)
if ! grep -qF -- "-f sha=" <<<"$put_line"; then
  echo "FAIL: existing cask PUT should set sha" >&2
  exit 1
fi

echo "=== failed asset listing ==="
status=0
FAIL_LISTING=yes run_mode existing "$SHA" || status=$?
[ "$status" -eq 22 ] || { echo "FAIL: listing failure did not stop publication" >&2; exit 1; }
assert_contains "$PITEX_GH_LOG" "release view nightly --json assets" "asset listing was attempted"
assert_count "$PITEX_GH_LOG" "SHA256SUMS" 0 "failed listing replaced the previous SHA256SUMS"
assert_count "$PITEX_GH_LOG" "nightly.json" 0 "failed listing still advanced nightly.json"
assert_count "$PITEX_GH_LOG" "install-pitex-deb.sh" 0 "failed listing clobbered install-pitex-deb.sh"
assert_count "$PITEX_GH_LOG" "git/refs" 0 "failed listing advanced the tag"

echo "=== failed manifest upload ==="
status=0
FAIL_MANIFEST=yes run_mode existing "$SHA" || status=$?
[ "$status" -eq 22 ] || { echo "FAIL: manifest failure did not stop publication" >&2; exit 1; }
assert_contains "$PITEX_GH_LOG" "release upload nightly dist/nightly.json" "manifest was attempted"
# Transitional SHA256SUMS was uploaded before nightly.json and still verifies the previous release.
assert_contains "$work/live-SHA256SUMS" "1111111111111111111111111111111111111111111111111111111111111111  Pitex-Nightly-0.0.0-old-macos-arm64.dmg" "old DMG digest missing after failed manifest upload"
assert_contains "$work/live-SHA256SUMS" "2222222222222222222222222222222222222222222222222222222222222222  Pitex-Nightly-0.0.0-old-ubuntu24.04-amd64.deb" "old deb digest missing after failed manifest upload"
assert_contains "$work/live-SHA256SUMS" "Pitex-Nightly-${VERSION}-macos-arm64.dmg" "new DMG digest missing from transitional SHA256SUMS"
assert_count "$work/live-SHA256SUMS" "install-pitex-deb.sh" 1 "transitional SHA256SUMS must list install-pitex-deb.sh exactly once"
assert_contains "$work/live-SHA256SUMS" "3333333333333333333333333333333333333333333333333333333333333333  install-pitex-deb.sh" "transitional SHA256SUMS must keep live install-pitex-deb.sh digest"
assert_count "$PITEX_GH_LOG" "install-pitex-deb.sh" 0 "failed manifest upload clobbered install-pitex-deb.sh"
assert_count "$PITEX_GH_LOG" "release delete-asset" 0 "failed publication removed a previous download"
assert_count "$PITEX_GH_LOG" "git/refs" 0 "failed publication advanced the tag"
assert_count "$PITEX_GH_LOG" "pitex@nightly.rb" 0 "failed publication updated the cask"

echo "=== failed transitional SHA256SUMS upload ==="
status=0
FAIL_SUMS=yes run_mode existing "$SHA" || status=$?
[ "$status" -eq 22 ] || { echo "FAIL: SHA256SUMS failure did not stop publication" >&2; exit 1; }
assert_count "$PITEX_GH_LOG" "nightly.json" 0 "failed SHA256SUMS upload still advanced nightly.json"
assert_count "$PITEX_GH_LOG" "install-pitex-deb.sh" 0 "failed SHA256SUMS upload clobbered install-pitex-deb.sh"
assert_count "$PITEX_GH_LOG" "release delete-asset" 0 "failed SHA256SUMS upload deleted old assets"

echo "=== conflicting SHA256SUMS entry rejected ==="
status=0
CONFLICT_PREV_SUMS=yes run_mode existing "$SHA" || status=$?
[ "$status" -ne 0 ] || { echo "FAIL: conflicting SHA256SUMS entry was accepted" >&2; exit 1; }
assert_count "$PITEX_GH_LOG" "release upload nightly --clobber ${work}/tmp/SHA256SUMS" 0 "conflicting SHA256SUMS was uploaded"
assert_count "$PITEX_GH_LOG" "nightly.json" 0 "conflicting SHA256SUMS still advanced nightly.json"

echo "=== failed cask update ==="
status=0
FAIL_CASK=yes run_mode existing "$SHA" || status=$?
[ "$status" -eq 22 ] || { echo "FAIL: cask failure did not fail publish job" >&2; exit 1; }
assert_contains "$PITEX_GH_LOG" "pitex@nightly.rb" "cask PUT was attempted"
assert_count "$PITEX_GH_LOG" "release delete-asset" 0 "failed cask update deleted previous DMG/assets"
# The script changed (the old digest is 3333...) and cleanup never ran: the live
# sums must already match the new script and still verify the previous release.
assert_count "$PITEX_GH_LOG" "release upload nightly --clobber dist/install-pitex-deb.sh ${work}/tmp/SHA256SUMS" 1 "new install-pitex-deb.sh not uploaded together with its digest"
assert_count "$work/live-SHA256SUMS" "install-pitex-deb.sh" 1 "SHA256SUMS must list the new install-pitex-deb.sh exactly once"
assert_contains "$work/live-SHA256SUMS" "$(sha256sum < "$work/dist/install-pitex-deb.sh" | cut -d' ' -f1)  install-pitex-deb.sh" "live SHA256SUMS does not match the new install-pitex-deb.sh"
assert_contains "$work/live-SHA256SUMS" "1111111111111111111111111111111111111111111111111111111111111111  Pitex-Nightly-0.0.0-old-macos-arm64.dmg" "old DMG digest missing after the script cutover"
assert_contains "$work/live-SHA256SUMS" "Pitex-Nightly-${VERSION}-macos-arm64.dmg" "new DMG digest missing after the script cutover"

echo "=== existing release without HOMEBREW_TAP_TOKEN ==="
HOMEBREW_TAP_TOKEN="" run_mode existing "1111111111111111111111111111111111111111"
HOMEBREW_TAP_TOKEN="" check_common
assert_count "$PITEX_GH_LOG" "pitex@nightly.rb" 0 "cask step should be skipped without token"
assert_count "$PITEX_GH_LOG" "release delete-asset nightly Pitex-Nightly-0.0.0-old-macos-arm64.dmg" 1 "cleanup still removes old DMG when token is unset"
assert_count "$PITEX_GH_LOG" "release delete-asset nightly stale-old-asset.exe" 1 "cleanup still removes stale asset when token is unset"
assert_count "$PITEX_GH_LOG" "release delete-asset" 2 "only the two superseded assets deleted without token"

echo "check-nightly-publish OK"
