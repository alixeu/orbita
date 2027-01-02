#!/bin/sh
# Run from any directory. The package gate always builds the checkout it tested.
set -eu
unset CDPATH
cd "$(dirname "$0")"

prepare_pi() {
    npm ci --prefix tests/offline --ignore-scripts --no-audit --no-fund
}

mode=${1:-test}
progress() { :; }
if [ -t 1 ] && [ -t 2 ] && { [ "$mode" = prepare ] || [ "$mode" = package ]; }; then
    mkdir -p target/qa
    log=$(mktemp "$PWD/target/qa/$mode.XXXXXX")
    exec 3>&2 >"$log" 2>&1
    progress() {
        filled=$((20 * $1 / $2))
        bar=$(printf '%*s' "$filled" '' | tr ' ' '#')
        printf '\r[%-20s] %3d%%  %-30s' "$bar" "$((100 * $1 / $2))" "$3" >&3
    }
    finish() {
        rc=$?
        if [ "$rc" -eq 0 ]; then
            progress 1 1 '完成'
            printf '\n' >&3
            if [ "$mode" = package ]; then printf '%s\n' "$dmg" >&3; fi
        else
            printf '\n检查失败 (exit %s)\n' "$rc" >&3
            tail -n 35 "$log" >&3
        fi
        printf '日志  %s\n' "$log" >&3
    }
    trap finish EXIT
fi
case $mode in
    core) exec cargo test --locked -p orbita --all-targets ;;
    test)
        if [ "$(uname -s)" != Darwin ]; then
            echo 'Running core tests only. The desktop build requires macOS.'
            exec cargo test --locked -p orbita --all-targets
        fi ;;
    prepare)
        progress 0 2 '安装 Pi 依赖'
        prepare_pi
        progress 1 2 '编译 Rust 测试'
        cargo test --locked -p orbita --no-run
        exit 0 ;;
    offline) ;;
    package|accept)
        progress 0 8 '检查环境和依赖'
        if [ "$(uname -s)-$(uname -m)" != Darwin-arm64 ]; then
            echo 'Packaging requires Apple silicon and macOS.' >&2
            exit 1
        fi ;;
    *) echo 'Usage: sh check.sh [test|core|prepare|offline|package|accept]' >&2; exit 2 ;;
esac

if [ "$mode" = accept ]; then
    mkdir -p target/qa
    run=$(mktemp -d "$PWD/target/qa/accept.XXXXXX")
    echo "Acceptance evidence: $run/report.txt and $run/check.log"
    exec 3>&1 >"$run/check.log" 2>&1
    report() {
        printf '%s\n' "$*"
        printf '%s\n' "$*" | tee -a "$run/report.txt" >&3
    }
    trap 'rc=$?; if [ "$rc" -ne 0 ]; then report "FAIL (exit $rc). See $run/check.log"; fi' EXIT
    # Keep toolchain caches available while isolating app state and Git settings.
    export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
    export npm_config_cache="${npm_config_cache:-${NPM_CONFIG_CACHE:-$HOME/.npm}}"
    unset GIT_CONFIG_GLOBAL PI_CODING_AGENT_DIR
    export HOME="$run/home" ORBITA_OUTPUT_DIR="$run/macos"
    mkdir "$HOME"
    report "Running desktop build, core tests, offline and release checks in $run"
else
    report() { :; }
fi

# Do not let a parent process impersonate an isolated fixture child.
unset ORBITA_APP_HOME PI_ARCHIVE_TEST_HOME ORBITA_TEST_HOME PI_WORKFLOW_FIXTURE_HOME \
    ORBITA_TEST_MODULES ORBITA_TELEGRAM_TOKEN PI_LOOP_TELEGRAM_TOKEN

# Include untracked inputs and source exports. Never follow links out of the tree.
source_digest() {
    python3 -I -B - "$@" <<'PY'
import hashlib, sys
from pathlib import Path

def inputs(path):
    if path.is_symlink():
        sys.exit(f"Unexpected source symlink: {path}")
    if path.is_dir():
        for child in sorted(path.iterdir()):
            if not child.name.startswith('.') and child.name not in {'target', 'node_modules', '__pycache__'}:
                yield from inputs(child)
    elif path.is_file():
        yield f'{hashlib.sha256(path.read_bytes()).hexdigest()}  {path}\n'
    else:
        sys.exit(f"Missing or invalid source input: {path}")

roots = ['Cargo.toml', 'Cargo.lock', 'check.sh', 'app', 'assets', 'src', 'tests']
roots += [p for p in ('build.rs', 'rust-toolchain', 'rust-toolchain.toml', 'benches', 'examples')
          if Path(p).exists()]
if not Path('.cargo').is_symlink():
    roots += [p for p in ('.cargo/config', '.cargo/config.toml') if Path(p).exists()]
else:
    sys.exit('Unexpected source symlink: .cargo')
manifest = ''.join(line for root in roots for line in inputs(Path(root))).encode()
if len(sys.argv) > 1:
    Path(sys.argv[1]).write_bytes(manifest)
print(hashlib.sha256(manifest).hexdigest())
PY
}

verify_sources() {
    current=$(source_digest)
    if [ "${#current}" -ne 64 ] || [ "$current" != "$baseline" ]; then
        echo "Source inputs changed $1. Discard this run and repeat verification." >&2
        exit 1
    fi
}

case $mode in
    accept) baseline=$(source_digest "$run/sources.sha256")
        report "Source manifest SHA-256 $baseline" ;;
    package) baseline=$(source_digest) ;;
esac

pi_ready() {
    [ -x "$modules/.bin/pi" ] && node -e '
        const name = "@earendil-works/pi-coding-agent";
        const lock = require("./tests/offline/package-lock.json").packages;
        const installed = require("./tests/offline/node_modules/" + name + "/package.json");
        const cache = require("./tests/offline/node_modules/.package-lock.json").packages;
        if (installed.version !== lock["node_modules/" + name].version ||
            Object.entries(lock).some(([key, entry]) => key && !entry.optional &&
                (!cache[key] || cache[key].integrity !== entry.integrity))) process.exit(1);
    '
}

if [ "$mode" != test ]; then
    modules="$PWD/tests/offline/node_modules"
    if ! pi_ready; then
        if [ "$mode" != accept ]; then
            echo 'Prepare the pinned Pi and Cargo dependencies with Node.js 22.22.3 and sh check.sh prepare.' >&2
            exit 1
        fi
        if [ -L "$modules" ]; then
            echo "Refusing to reinstall through symlink: $modules" >&2
            exit 1
        fi
        prepare_pi
        pi_ready
    fi
fi

if [ "$mode" != offline ]; then
    progress 1 8 '编译桌面应用'
    cargo build --locked -p orbita-app --bin orbita-app
    report 'PASS desktop build'
    progress 2 8 '运行核心测试'
    cargo test --locked -p orbita --all-targets -- --format pretty
    report 'PASS core tests'
fi
if [ "$mode" != test ]; then
    # Exercise each independent fixture even when an earlier one fails.
    progress 3 8 '运行离线集成测试'
    status=0
    PATH="$modules/.bin:$PATH" node --test tests/*.cjs tests/codemode.mjs || status=1
    python3 -EsB tests/test_codemode_eval.py || status=1
    node tests/workspace-tools.mjs "$modules/.bin/pi" || status=1
    hook=workflow::hook_agent::tests::pinned_pi_extra_hook_full_access
    gate=pi::tests::pinned_pi_before_tool_blocks_native_write
    reply=workflow::reply::tests::pinned_reply
    sample=workflow::sample::tests::pi_cli_uses_one_loopback_request
    result=$(PATH="$modules/.bin:$PATH" ORBITA_TEST_MODULES="$modules" cargo test --locked --offline -p orbita \
        --lib --test workflow_pi -- --ignored --exact real_pi "$hook" "$gate" "$reply" "$sample" --test-threads=1 --format pretty) || status=1
    printf '%s\n' "$result"
    for test_name in real_pi "$hook" "$gate" "$reply" "$sample"; do
        if ! printf '%s\n' "$result" | grep -Fxq "test $test_name ... ok"; then
            echo "Missing successful offline Pi test: $test_name" >&2
            status=1
        fi
    done
    [ "$status" -eq 0 ] || exit "$status"
    report 'PASS offline tools and Pi integrations'
fi
verify_install() (
    output=$(sh app/packaging/verify-install.sh "$1") || {
        printf '%s\n' "$output" >&2
        exit 1
    }
    for receipt in \
        'PASS read-only signed DMG copy and detach' \
        'PASS installed signatures, resources and runtime notices' \
        'PASS installed Node, locked dependencies, Pi version and offline RPC get_state' \
        'PASS installed orbita startup project=none' \
        'PASS installed orbita startup project=loaded'
    do
        if ! printf '%s\n' "$output" | grep -Fxq "$receipt"; then
            printf '%s\nMissing install receipt: %s\n' "$output" "$receipt" >&2
            exit 1
        fi
    done
    if [ "$mode" = accept ]; then report "$output"; else printf '%s\n' "$output"; fi
)

verify_startup() (
    executable=$(cd "$(dirname "$bin")" && pwd)/${bin##*/}
    # Older releases ignore unknown arguments and would open a native window.
    if ! LC_ALL=C grep -aFq 'PASS orbita startup project=' "$executable"; then
        echo 'Missing headless startup marker in packaged executable' >&2
        exit 1
    fi
    root=$(mktemp -d /private/tmp/orbita-startup.XXXXXX)
    trap 'rm -rf "$root"' EXIT
    isolated() {
        env -i HOME="$home" TMPDIR="$home" ORBITA_APP_HOME="$home/orbita" \
            PATH=/usr/bin:/bin:/usr/sbin:/sbin GIT_CONFIG_NOSYSTEM=1 \
            GIT_CONFIG_GLOBAL=/dev/null GIT_ALLOW_PROTOCOL=file "$@"
    }
    for state in none loaded; do
        home="$root/$state"
        mkdir "$home"
        cd "$home"
        if [ "$state" = loaded ]; then
            mkdir orbita project
            printf '{"project":"%s/project"}\n' "$home" >orbita/library.json
            cd project
            printf '[pi]\nmodel="fixture/parent"\n' >.loop.toml
            isolated git init -q --template=
            isolated git add .loop.toml
            isolated git -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm Startup
            cd "$home" # Only the saved library should identify the project.
        fi
        isolated "$executable" --check-startup >"$home/output"
        receipt="PASS orbita startup project=$state"
        printf '%s\n' "$receipt" | cmp - "$home/output"
        if [ "$mode" = accept ]; then report "$receipt"; else echo "$receipt"; fi
    done
)

if [ "$mode" = package ] || [ "$mode" = accept ]; then
    unset ORBITA_BINARY
    verify_sources 'during verification'
    progress 4 8 '构建应用和磁盘映像'
    sh app/package.sh
    target=${CARGO_TARGET_DIR:-"$PWD/target"}
    output=${ORBITA_OUTPUT_DIR:-"$target/macos"}
    app="$output/orbita.app"
    dmg="$output/orbita.dmg"
    bin="$app/Contents/MacOS/orbita-app"
    release="$target/release/orbita-app"
    progress 5 8 '验证签名和产物'
    for file in "$release" "$bin" "$dmg"; do
        if [ ! -f "$file" ] || [ ! -s "$file" ]; then
            echo "Missing or empty artifact: $file" >&2
            exit 1
        fi
    done
    test ! -e "$dmg.sha256"
    test -x "$bin"
    test "$(lipo -archs "$bin")" = arm64
    codesign --verify --strict -R='identifier "dev.orbita.desktop"' "$app"
    codesign --verify --strict -R='identifier "dev.orbita.desktop.dmg"' "$dmg"
    hdiutil verify -quiet "$dmg"
    # Reproduce bundle signing because stripping signatures can leave different Mach-O headers.
    (
        copies=$(mktemp -d "$output/.compare.XXXXXX")
        trap 'rm -rf "$copies"' EXIT
        ditto "$app" "$copies/verify.app"
        signed="$copies/verify.app/Contents/MacOS/orbita-app"
        install -m 755 "$release" "$signed"
        codesign --force --sign - --timestamp=none "$copies/verify.app"
        codesign --verify --strict -R='identifier "dev.orbita.desktop"' "$copies/verify.app"
        cmp "$signed" "$bin"
    )
    progress 6 8 '验证应用启动'
    verify_startup
    progress 7 8 '验证安装和启动'
    verify_install "$dmg"
    verify_sources 'during packaging'
    report "PASS packaged executable matches independently signed Cargo release: $bin"
    report "PASS signed app and verified disk image: $dmg"
fi
