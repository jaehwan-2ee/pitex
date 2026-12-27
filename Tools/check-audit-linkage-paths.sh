#!/usr/bin/env bash
# Regression check for PreviewEngine/tools/audit-linkage.sh on Linux.
# Fakes a Darwin environment and exercises @loader_path traversal through
# paths containing spaces, including a cycle, a diamond, a self-referential
# library, and a forbidden-library case. Wraps every audit run in timeout(1).
set -euo pipefail

cd "$(dirname "$0")/.."
root=$(mktemp -d "/tmp/pitex audit linkage.XXXXXX")
trap 'rm -rf -- "$root"' EXIT

bin_dir="$root/bin"
mkdir -p "$bin_dir"
export PATH="$bin_dir:$PATH"

cat > "$bin_dir/uname" <<'EOF'
#!/bin/sh
echo Darwin
EOF
chmod +x "$bin_dir/uname"

cat > "$bin_dir/otool" <<'EOF'
#!/bin/sh
path=$2
base=$(basename "$path")
helpers=$(dirname "$path")
contents=$(dirname "$helpers")
app=$(basename "$(dirname "$contents")")

echo "Binary:"
case "$app" in
  "Pitex Straight.app")
    case "$base" in
      pitex-preview)
        echo "    @loader_path/libhelper.dylib (compatibility version 1.0.0)"
        ;;
      libhelper.dylib)
        echo "    @loader_path/libdep.dylib (compatibility version 1.0.0)"
        ;;
      libdep.dylib)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
      pitex-preview-xetex)
        echo "    @loader_path/libxetexhelper.dylib (compatibility version 1.0.0)"
        ;;
      libxetexhelper.dylib)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
  "Pitex Cycle.app")
    case "$base" in
      pitex-preview)
        echo "    @loader_path/cycle-A.dylib (compatibility version 1.0.0)"
        ;;
      pitex-preview-xetex)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
      cycle-A.dylib)
        echo "    @loader_path/cycle-B.dylib (compatibility version 1.0.0)"
        ;;
      cycle-B.dylib)
        echo "    @loader_path/cycle-A.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
  "Pitex Diamond.app")
    case "$base" in
      pitex-preview)
        echo "    @loader_path/diamond-B.dylib (compatibility version 1.0.0)"
        echo "    @loader_path/diamond-C.dylib (compatibility version 1.0.0)"
        ;;
      pitex-preview-xetex)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
      diamond-B.dylib)
        echo "    @loader_path/diamond-D.dylib (compatibility version 1.0.0)"
        ;;
      diamond-C.dylib)
        echo "    @loader_path/diamond-D.dylib (compatibility version 1.0.0)"
        ;;
      diamond-D.dylib)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
  "Pitex Selfref.app")
    case "$base" in
      pitex-preview)
        echo "    @loader_path/selfref.dylib (compatibility version 1.0.0)"
        ;;
      pitex-preview-xetex)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
      selfref.dylib)
        echo "    @loader_path/selfref.dylib (compatibility version 1.0.0)"
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
  "Forbidden Test.app")
    case "$base" in
      pitex-preview|pitex-preview-xetex)
        echo "    @loader_path/libmupdf.dylib (compatibility version 1.0.0)"
        ;;
      libmupdf.dylib)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
  "Forbidden Rpath.app")
    case "$base" in
      pitex-preview|pitex-preview-xetex)
        echo "    @rpath/libmupdf.dylib (compatibility version 1.0.0)"
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
  "Forbidden Relative.app")
    case "$base" in
      pitex-preview|pitex-preview-xetex)
        echo "    libmupdf.dylib (compatibility version 1.0.0)"
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
  "Forbidden Space.app")
    case "$base" in
      pitex-preview|pitex-preview-xetex)
        echo "    /Applications/Pitex Nightly.app/Contents/Helpers/libmupdf.dylib (compatibility version 1.0.0)"
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
  "Forbidden Space Transitive.app")
    case "$base" in
      pitex-preview)
        echo "    /Applications/Forbidden Space Transitive.app/Contents/Helpers/libspacehelper.dylib (compatibility version 1.0.0)"
        ;;
      pitex-preview-xetex)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
      libspacehelper.dylib)
        echo "    @loader_path/libmupdf.dylib (compatibility version 1.0.0)"
        ;;
      libmupdf.dylib)
        echo "    /usr/lib/libSystem.dylib (compatibility version 1.0.0)"
        ;;
    esac
    ;;
esac
EOF
chmod +x "$bin_dir/otool"

cat > "$bin_dir/nm" <<'EOF'
#!/usr/bin/env bash
args=("$@")
path=${args[${#args[@]} - 1]}
base=$(basename "$path")
case "${args[*]}" in
  *-gU*)
    if [ "${FAKE_EMPTY_NM_GU:-0}" != 1 ]; then
      echo "_main"
    fi
    exit 0
    ;;
  *-gu*)
    if [ "$base" = "pitex-preview-xetex" ]; then
      echo "TECkit_ConvertBuffer"
    fi
    ;;
esac
EOF
chmod +x "$bin_dir/nm"

cat > "$bin_dir/cargo" <<'EOF'
#!/bin/sh
# Stand in for the preview-provenance cargo run during this path check.
exit 0
EOF
chmod +x "$bin_dir/cargo"

helpers() {
  local app="$1"
  local dir="$root/$app/Contents/Helpers"
  mkdir -p "$dir"
  for exe in pitex-preview pitex-preview-xetex; do
    touch "$dir/$exe"
    chmod +x "$dir/$exe"
  done
  case "$app" in
    "Pitex Cycle.app") touch "$dir/cycle-A.dylib" "$dir/cycle-B.dylib" ;;
    "Pitex Diamond.app") touch "$dir/diamond-B.dylib" "$dir/diamond-C.dylib" "$dir/diamond-D.dylib" ;;
    "Pitex Selfref.app") touch "$dir/selfref.dylib" ;;
    "Forbidden Test.app") touch "$dir/libmupdf.dylib" ;;
  esac
  echo "$dir"
}

straight=$(helpers "Pitex Straight.app")
cycle=$(helpers "Pitex Cycle.app")
diamond=$(helpers "Pitex Diamond.app")
selfref=$(helpers "Pitex Selfref.app")
forbidden=$(helpers "Forbidden Test.app")
forbidden_rpath=$(helpers "Forbidden Rpath.app")
forbidden_relative=$(helpers "Forbidden Relative.app")
forbidden_space=$(helpers "Forbidden Space.app")
forbidden_space_transitive=$(helpers "Forbidden Space Transitive.app")

run_audit() {
  local dir="$1"
  shift
  timeout 20s PreviewEngine/tools/audit-linkage.sh "$dir" 2>&1 || local rc=$?
  : "${rc:=0}"
  if [ "$rc" -eq 124 ]; then
    echo "TIMEOUT" >&2
    return 124
  fi
  return "$rc"
}

count_line() {
  local text="$1"
  local needle="$2"
  printf '%s\n' "$text" | grep -cE -- "$needle" || true
}

# Straight chain through a path containing a space.
out=$(run_audit "$straight") || { echo "FAIL: straight chain audit" >&2; printf '%s\n' "$out"; exit 1; }
printf '%s\n' "$out"
[ "$(count_line "$out" "libdep\\.dylib")" -eq 2 ] || { echo "FAIL: straight chain visit count" >&2; exit 1; }
printf '%s\n' "$out" | grep -q "audit OK" || { echo "FAIL: straight chain not OK" >&2; exit 1; }

# Cycle A -> B -> A must terminate (not loop forever).
out=$(run_audit "$cycle") || { echo "FAIL: cycle audit" >&2; printf '%s\n' "$out"; exit 1; }
printf '%s\n' "$out"
[ "$(count_line "$out" "cycle-A\\.dylib.*<- cycle-B\\.dylib")" -eq 1 ] || { echo "FAIL: cycle-A from cycle-B count" >&2; exit 1; }
[ "$(count_line "$out" "cycle-B\\.dylib.*<- cycle-A\\.dylib")" -eq 1 ] || { echo "FAIL: cycle-B from cycle-A count" >&2; exit 1; }
printf '%s\n' "$out" | grep -q "audit OK" || { echo "FAIL: cycle not OK" >&2; exit 1; }

# Diamond A -> B, A -> C, B -> D, C -> D must visit D once.
out=$(run_audit "$diamond") || { echo "FAIL: diamond audit" >&2; printf '%s\n' "$out"; exit 1; }
printf '%s\n' "$out"
[ "$(count_line "$out" "diamond-D\\.dylib.*<- diamond-B\\.dylib")" -eq 1 ] || { echo "FAIL: diamond-D from B count" >&2; exit 1; }
[ "$(count_line "$out" "diamond-D\\.dylib.*<- diamond-C\\.dylib")" -eq 1 ] || { echo "FAIL: diamond-D from C count" >&2; exit 1; }
[ "$(count_line "$out" "libSystem\\.dylib.*<- diamond-D\\.dylib")" -eq 1 ] || { echo "FAIL: diamond-D system-lib count" >&2; exit 1; }
printf '%s\n' "$out" | grep -q "audit OK" || { echo "FAIL: diamond not OK" >&2; exit 1; }

# Self-referential LC_ID_DYLIB line must not recurse.
out=$(run_audit "$selfref") || { echo "FAIL: selfref audit" >&2; printf '%s\n' "$out"; exit 1; }
printf '%s\n' "$out"
[ "$(count_line "$out" "selfref\\.dylib.*<- selfref\\.dylib")" -eq 1 ] || { echo "FAIL: selfref self-line count" >&2; exit 1; }
[ "$(count_line "$out" "libSystem\\.dylib.*<- selfref\\.dylib")" -eq 1 ] || { echo "FAIL: selfref system-lib count" >&2; exit 1; }
printf '%s\n' "$out" | grep -q "audit OK" || { echo "FAIL: selfref not OK" >&2; exit 1; }

# Forbidden libraries (direct, @rpath, relative, spaced absolute, and transitive spaced) must fail.
for bad_dir in "$forbidden" "$forbidden_rpath" "$forbidden_relative" "$forbidden_space" "$forbidden_space_transitive"; do
  if out=$(run_audit "$bad_dir"); then
    echo "FAIL: forbidden library should have failed the audit: $bad_dir" >&2
    exit 1
  fi
  printf '%s\n' "$out" | grep -q "links a forbidden library" || {
    echo "FAIL: expected forbidden-library failure for $bad_dir" >&2
    printf '%s\n' "$out" >&2
    exit 1
  }
done
echo "Forbidden cases (@loader_path, @rpath, relative, spaced path, transitive spaced) failed as expected"

# Empty nm -gU output on Darwin must fail closed.
if out=$(FAKE_EMPTY_NM_GU=1 run_audit "$straight"); then
  echo "FAIL: empty nm -gU should have failed the audit" >&2
  exit 1
fi
printf '%s\n' "$out" | grep -q "no readable defined symbols" || {
  echo "FAIL: expected empty defined-symbols failure" >&2
  printf '%s\n' "$out" >&2
  exit 1
}
echo "Empty Darwin nm -gU check failed as expected"

# Real Linux ELF stripped binary check (when running on Linux with cc + strip).
orig_path=${PATH#"$bin_dir:"}
if [ "$(PATH="$orig_path" uname)" = Linux ] && PATH="$orig_path" command -v cc >/dev/null 2>&1 && PATH="$orig_path" command -v strip >/dev/null 2>&1; then
  elf_dir="$root/linux-stripped"
  cargo_only="$root/cargo-only"
  mkdir -p "$elf_dir" "$cargo_only"
  cp "$bin_dir/cargo" "$cargo_only/cargo"
  printf '#!/bin/sh\nexit 1\n' > "$cargo_only/dpkg"
  chmod +x "$cargo_only/dpkg"
  cat > "$elf_dir/bad.c" <<'EOF'
#include <stdio.h>
void TECkit_ConvertBuffer(void) { puts("static teckit"); }
void fz_render(void) { puts("mupdf"); }
int main(void) { TECkit_ConvertBuffer(); fz_render(); return 0; }
EOF
  PATH="$orig_path" cc "$elf_dir/bad.c" -o "$elf_dir/pitex-preview"
  PATH="$orig_path" cc "$elf_dir/bad.c" -o "$elf_dir/pitex-preview-xetex"
  PATH="$orig_path" strip --strip-unneeded "$elf_dir/pitex-preview"
  PATH="$orig_path" strip "$elf_dir/pitex-preview-xetex"
  if out=$(PATH="$cargo_only:$orig_path" timeout 20s PreviewEngine/tools/audit-linkage.sh "$elf_dir" 2>&1); then
    echo "FAIL: stripped Linux binary should have failed audit-linkage.sh" >&2
    exit 1
  fi
  printf '%s\n' "$out" | grep -q "no readable symbol table" || {
    echo "FAIL: expected missing-symbol-table failure for stripped Linux binary" >&2
    printf '%s\n' "$out" >&2
    exit 1
  }
  echo "Stripped Linux ELF check failed as expected"
fi

# Regression check for Tools/bundle-preview-engine-macos.sh resolve_dep():
# DEP_SEARCH_DIRS must take precedence over Homebrew ($BREW/lib and Cellar)
# and preserve directory paths containing spaces.
(
  rpath_work="$root/bundle-rpath"
  mkdir -p \
    "$rpath_work/brew/lib" \
    "$rpath_work/brew/Cellar/harfbuzz/1.0/lib" \
    "$rpath_work/brew/Cellar/kegonly/2.0/lib" \
    "$rpath_work/priv deps/lib" \
    "$rpath_work/second dir/lib" \
    "$rpath_work/payload"
  printf 'BREW_LIB' > "$rpath_work/brew/lib/libharfbuzz.0.dylib"
  printf 'BREW_CELLAR' > "$rpath_work/brew/Cellar/harfbuzz/1.0/lib/libharfbuzz.0.dylib"
  printf 'PRIV_CLEAN' > "$rpath_work/priv deps/lib/libharfbuzz.0.dylib"
  printf 'SECOND_LIB' > "$rpath_work/second dir/lib/libteckit.0.dylib"
  printf 'BREW_FALLBACK' > "$rpath_work/brew/lib/libbrewonly.0.dylib"
  printf 'CELLAR_FALLBACK' > "$rpath_work/brew/Cellar/kegonly/2.0/lib/libkegonly.0.dylib"

  eval "$(sed -n '/^realpath_of()/,/^resolve_dep()/p' Tools/bundle-preview-engine-macos.sh | sed '$d')"
  eval "$(sed -n '/^resolve_dep()/,/^}/p' Tools/bundle-preview-engine-macos.sh)"

  BREW="$rpath_work/brew"
  PAYLOAD="$rpath_work/payload"
  DEP_SEARCH_DIRS=":$rpath_work/priv deps/lib:$rpath_work/second dir/lib:"

  got=$(resolve_dep "@rpath/libharfbuzz.0.dylib" "$PAYLOAD/pitex-preview-xetex")
  [ "$(cat "$got")" = "PRIV_CLEAN" ] || { echo "FAIL: DEP_SEARCH_DIRS did not beat Homebrew: $got" >&2; exit 1; }

  got=$(resolve_dep "@rpath/libteckit.0.dylib" "$PAYLOAD/pitex-preview-xetex")
  [ "$(cat "$got")" = "SECOND_LIB" ] || { echo "FAIL: spaced second DEP_SEARCH_DIRS entry failed: $got" >&2; exit 1; }

  got=$(resolve_dep "@rpath/libbrewonly.0.dylib" "$PAYLOAD/pitex-preview-xetex")
  [ "$(cat "$got")" = "BREW_FALLBACK" ] || { echo "FAIL: Homebrew lib fallback failed: $got" >&2; exit 1; }

  got=$(resolve_dep "@rpath/libkegonly.0.dylib" "$PAYLOAD/pitex-preview-xetex")
  [ "$(cat "$got")" = "CELLAR_FALLBACK" ] || { echo "FAIL: Homebrew Cellar fallback failed: $got" >&2; exit 1; }

  if resolve_dep "@rpath/libmissing.0.dylib" "$PAYLOAD/pitex-preview-xetex" >/dev/null 2>&1; then
    echo "FAIL: missing @rpath dylib should have failed resolve_dep" >&2
    exit 1
  fi

  if resolve_dep "librel.dylib" "$PAYLOAD/pitex-preview-xetex" >/dev/null 2>&1; then
    echo "FAIL: bare relative dylib should have failed resolve_dep" >&2
    exit 1
  fi

  got=$(resolve_dep "/usr/lib/libSystem.B.dylib" "$PAYLOAD/pitex-preview-xetex")
  [ -z "$got" ] || { echo "FAIL: system library should print nothing: $got" >&2; exit 1; }

  # enqueue_deps must preserve spaced paths from otool -L.
  eval "$(sed -n '/^enqueue_deps()/,/^}/p' Tools/bundle-preview-engine-macos.sh)"
  WORK="$rpath_work/work"
  QUEUE="$WORK/queue"
  mkdir -p "$WORK"
  : > "$WORK/copied.tsv"
  : > "$QUEUE"
  spaced_bin="$rpath_work/priv deps/lib/libharfbuzz.0.dylib"
  spaced_otool_dir="$rpath_work/spaced-bin"
  mkdir -p "$spaced_otool_dir"
  cat > "$spaced_otool_dir/otool" <<OTOOLEOF
#!/bin/sh
echo "$spaced_bin:"
echo "    $spaced_bin (compatibility version 1.0.0, current version 1.0.0)"
echo "    $rpath_work/second dir/lib/libteckit.0.dylib (compatibility version 1.0.0, current version 1.0.0)"
echo "    /usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1.0.0)"
OTOOLEOF
  chmod +x "$spaced_otool_dir/otool"
  PATH="$spaced_otool_dir:$PATH" enqueue_deps "$spaced_bin" "libharfbuzz.0.dylib"
  grep -qF "$rpath_work/second dir/lib/libteckit.0.dylib" "$WORK/copied.tsv" || {
    echo "FAIL: enqueue_deps did not preserve spaced otool -L path" >&2
    exit 1
  }
)
echo "bundle-preview-engine-macos resolve_dep precedence and spaced-path checks OK"

echo "check-audit-linkage-paths OK"
