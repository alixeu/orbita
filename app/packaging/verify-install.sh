#!/bin/sh
# Verify a trusted local build. Ad hoc signatures establish integrity, not provenance.
set -eu
unset CDPATH
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
here=$(cd "$(dirname "$0")" && pwd -P)
dmg=${1:?usage: sh app/packaging/verify-install.sh path/to/orbita.dmg}
test -s "$dmg"
codesign --verify --strict -R='identifier "dev.orbita.desktop.dmg"' "$dmg"
hdiutil verify -quiet "$dmg"
root=$(mktemp -d /private/tmp/orbita-install.XXXXXX)
volume="$root/mount"
app="$root/Installed Applications/orbita.app"
cleanup() {
    cd /
    if mount | grep -Fq " on $volume ("; then
        hdiutil detach -quiet "$volume" || { echo "Detach $volume before removing $root" >&2; exit 1; }
    fi
    rm -rf "$root"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
mkdir "$volume" "${app%/*}"
hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$volume" -quiet "$dmg"
test ! -L "$volume/orbita.app"
ditto "$volume/orbita.app" "$app"
hdiutil detach -quiet "$volume"
echo 'PASS read-only signed DMG copy and detach'

contents="$app/Contents"
runtime="$contents/Resources/runtime"
bin="$contents/MacOS/orbita-app"
node="$runtime/bin/node"
addon="$runtime/node_modules/@earendil-works/pi-tui/native/darwin/prebuilds/darwin-arm64/darwin-platform.node"
codesign --verify --deep --strict -R='identifier "dev.orbita.desktop"' "$app"
plutil -lint "$contents/Info.plist"
cmp "$here/../Info.plist" "$contents/Info.plist"
test -s "$contents/Resources/AppIcon.icns"
notices="$contents/Resources/Notices"
cmp "$here/../../LICENSE" "$notices/orbita-LICENSE.txt"
for file in prism-ui-0.5.0-MIT.txt gpui-kit-0.13.0-Apache-2.0.txt; do
    cmp "$here/$file" "$notices/$file"
done
for file in Rust.txt README.txt Lucide-LICENSE.txt Lucide-Feather.txt MPL-2.0.txt option-ext-0.2.0.crate; do
    test -s "$notices/$file"
done
cmp "$here/../assets/icons/LICENSE" "$notices/Lucide-LICENSE.txt"
grep -Fq 'Cole Bemis' "$notices/Lucide-Feather.txt"
grep -Fq 'Mozilla Public License Version 2.0' "$notices/MPL-2.0.txt"
grep -Fq 'tar -xzf option-ext-0.2.0.crate' "$notices/README.txt"
grep -Fq '===== option-ext-0.2.0 | MPL-2.0' "$notices/Rust.txt"
(cd "$notices" && printf '%s  %s\n' 04744f49eae99ab78e0d5c0b603ab218f515ea8cfe5a456d7629ad883a3b6e7d option-ext-0.2.0.crate | shasum -a 256 -c -)
tar -xOf "$notices/option-ext-0.2.0.crate" option-ext-0.2.0/LICENSE.txt | cmp - "$notices/MPL-2.0.txt"
find "$app" -type l -print >"$root/links"
if test -s "$root/links"; then echo 'Unexpected symlink in installed bundle' >&2; exit 1; fi
for file in "$bin" "$node" "$addon"; do
    codesign --verify --strict "$file"
    test "$(lipo -archs "$file")" = arm64
    otool -L "$file" >"$root/dependencies"
    if tail -n +2 "$root/dependencies" | grep -Ev '^[[:space:]]+(/usr/lib/|/System/Library/)'; then
        echo "Unexpected dependency in $file" >&2; exit 1
    fi
done
cmp "$here/pi" "$runtime/bin/pi"
test -s "$runtime/Node-LICENSE"
grep -Fq 'Permission is hereby granted' "$runtime/Node-LICENSE"
for notice in node_modules/@aws-sdk/core/LICENSE node_modules/@earendil-works/pi-schema/THIRD_PARTY_NOTICES/typebox-LICENSE; do
    test -s "$runtime/$notice"
done
grep -Fq 'The MIT License' "$runtime/node_modules/data-uri-to-buffer/README.md"
# Old binaries can ignore unknown arguments and start a window.
LC_ALL=C grep -aFq 'PASS orbita startup project=' "$bin" || { echo 'Missing startup probe' >&2; exit 1; }
isolated() {
    env -i HOME="$home" TMPDIR="$home" ORBITA_APP_HOME="$home/orbita" PI_OFFLINE=1 \
        PATH="$PATH" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ALLOW_PROTOCOL=file "$@"
}
home="$root/runtime home"
mkdir "$home"
cd "$home"
if command -v node || command -v pi; then echo 'Unexpected system Node or Pi' >&2; exit 1; fi
(cd "$runtime" && isolated "$node" "$here/notices.cjs") >"$root/notices"
cmp "$root/notices" "$runtime/THIRD_PARTY_NOTICES.txt"
echo 'PASS installed signatures, resources and runtime notices'
isolated "$node" - "$runtime" "$here/../../tests/offline/package-lock.json" <<'JS'
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const runtime = process.argv[2];
const lock = require(process.argv[3]).packages;
const installed = require(runtime + '/node_modules/.package-lock.json').packages;
assert.equal(process.version, 'v22.22.3');
for (const [path, pkg] of Object.entries(installed)) {
    assert(pkg.integrity && pkg.integrity === lock[path]?.integrity, path);
    assert.equal(require(`${runtime}/${path}/package.json`).version, lock[path].version);
}
for (const [path, pkg] of Object.entries(lock)) {
    if (path && !pkg.dev && !pkg.optional) assert(installed[path], path);
}
const pi = (args, input = '') => execFileSync(runtime + '/bin/pi', args, {input, encoding:'utf8', timeout:30000, killSignal:'SIGKILL'});
assert.equal(pi(['--version']).trim(), '1.12.0');
const output = pi(['--mode','rpc','--offline','--no-session','--no-extensions','--no-skills','--no-prompt-templates','--no-themes'], '{"type":"get_state","id":"install"}\n');
const response = JSON.parse(output);
assert.equal(response.type, 'response');
assert.equal(response.id, 'install');
assert.equal(response.command, 'get_state');
assert.equal(response.success, true);
assert.match(response.data.sessionId, /\S+/);
assert.equal(response.data.messageCount, 0);
console.log('PASS installed Node, locked dependencies, Pi version and offline RPC get_state');
JS
for state in none loaded; do
    home="$root/$state home"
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
        cd "$home"
    fi
    isolated "$node" -e 'process.stdout.write(require("node:child_process").execFileSync(process.argv[1], ["--check-startup"], {timeout:60000, killSignal:"SIGKILL"}))' "$bin" >output
    printf 'PASS orbita startup project=%s\n' "$state" | cmp - output
    echo "PASS installed orbita startup project=$state"
done
