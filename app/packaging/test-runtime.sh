#!/bin/sh
# Exercise only the runtime, without building or installing Orbita.
set -eu
unset CDPATH
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/home"
sh "$here/stage-runtime.sh" "$work/runtime"
installed="$work/Installed Orbita/runtime"
mkdir "${installed%/*}"
mv "$work/runtime" "$installed"
cd "$work/home"
for executable in "$installed/bin/node" "$installed/node_modules/@earendil-works/pi-tui/native/darwin/prebuilds/darwin-arm64/darwin-platform.node"; do
    codesign --verify --strict "$executable"
done
test -s "$installed/Node-LICENSE"
test -s "$installed/THIRD_PARTY_NOTICES.txt"
test "$(env -i HOME="$PWD" PATH=/usr/bin:/bin "$installed/bin/pi" --version)" = 1.12.0
env -i HOME="$PWD" PATH="$installed/bin:/usr/bin:/bin" node --input-type=module - "$installed" <<'JS'
import {pathToFileURL} from 'node:url';
import assert from 'node:assert/strict';
assert.equal(process.version, 'v22.22.3');
const base = pathToFileURL(process.argv[2] + '/node_modules/@earendil-works/');
const ai = await import(new URL('pi-ai/dist/providers/all.js', base));
assert(ai.getBuiltinProviders().includes('openai'));
assert(ai.getBuiltinModels('anthropic').length > 0);
JS
printf '%s\n' 'PASS relocated signed runtime, Pi CLI and offline provider catalog'
