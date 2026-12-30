#!/bin/sh
set -eu
unset CDPATH
here=$(cd "$(dirname "$0")" && pwd)
source_dir="$here/../../tests/offline"
runtime=${1:?expected a new runtime directory}
node=$(node -p 'process.execPath')
if [ "$("$node" --version)" != v22.22.3 ] || [ "$(lipo -archs "$node")" != arm64 ]; then
    echo 'Use the official Node.js 22.22.3 arm64 distribution.' >&2
    exit 1
fi
mkdir "$runtime"
mkdir "$runtime/bin"
install -m 755 "$node" "$runtime/bin/node"
install -m 644 "${node%/bin/node}/LICENSE" "$runtime/Node-LICENSE"
install -m 755 "$here/pi" "$runtime/bin/pi"
# Reinstall from verified tarballs. Never copy a developer's mutable node_modules.
cp "$source_dir/package.json" "$source_dir/package-lock.json" "$runtime/"
npm ci --prefix "$runtime" --offline --ignore-scripts --no-audit --no-fund --no-bin-links --omit=dev
cd "$runtime"
rm package.json package-lock.json
native=node_modules/@earendil-works/pi-tui/native
rm -rf "$native/linux" "$native/win32" "$native/darwin/prebuilds/darwin-x64"
addon="$native/darwin/prebuilds/darwin-arm64/darwin-platform.node"
for file in bin/node "$addon"; do
    test "$(lipo -archs "$file")" = arm64
    if otool -L "$file" | tail -n +2 | grep -Ev '^[[:space:]]+(/usr/lib/|/System/Library/)'; then
        echo "Unexpected external dependency in $file" >&2
        exit 1
    fi
    codesign --force --sign - --timestamp=none "$file"
    codesign --verify --strict "$file"
done
bin/node "$here/notices.cjs" > THIRD_PARTY_NOTICES.txt
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
version=$(env -i HOME="$home" PATH=/usr/bin:/bin "$PWD/bin/pi" --version)
test "$version" = 1.12.0 || { echo "Unexpected Pi version $version" >&2; exit 1; }
