#!/bin/sh
# Low-level assembly after the checks in sh check.sh package. Set ORBITA_BINARY to
# package an existing arm64 executable and ORBITA_OUTPUT_DIR to redirect both outputs.
set -eu
unset CDPATH

app_dir=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$app_dir/.." && pwd)
target=${CARGO_TARGET_DIR:-"$root/target"}
output=${ORBITA_OUTPUT_DIR:-"$target/macos"}
binary=${ORBITA_BINARY:-"$target/release/orbita-app"}

if [ -z "${ORBITA_BINARY:-}" ]; then
    minimum=$(plutil -extract LSMinimumSystemVersion raw "$app_dir/Info.plist")
    MACOSX_DEPLOYMENT_TARGET="$minimum" cargo build --locked --release -p orbita-app --bin orbita-app \
        --manifest-path "$root/Cargo.toml" --target-dir "$target"
fi
if [ ! -f "$binary" ] || [ "$(lipo -archs "$binary")" != arm64 ]; then
    echo "Expected an arm64 executable at $binary" >&2
    exit 1
fi

mkdir -p "$output"
output=$(cd "$output" && pwd)
app="$output/orbita.app"
dmg="$output/orbita.dmg"
stage="$output/.orbita-package"
bundle="$stage/image/orbita.app"
image="$stage/orbita.dmg"
# Only one writer may stage and replace these outputs at a time.
mkdir "$stage"
cleanup() {
    # If publication stopped between the two renames, roll back the new bundle.
    if [ -f "$image" ] && [ ! -d "$bundle" ] && [ -d "$app" ]; then
        mv "$app" "$bundle"
    fi
    if [ -d "$stage/previous.app" ] && [ ! -e "$app" ]; then
        mv "$stage/previous.app" "$app"
    fi
    rm -rf "$stage"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

check_output() {
    if [ ! -L "$1" ]; then
        [ -e "$1" ] || return 0
        codesign --verify --strict -R="identifier \"$2\"" "$1" && return 0
    fi
    echo "Refusing to replace unrelated output at $1" >&2
    exit 1
}
check_output "$app" dev.orbita.desktop
check_output "$dmg" dev.orbita.desktop.dmg
# Never publish an image beside a stale checksum.
if [ -e "$dmg.sha256" ] || [ -L "$dmg.sha256" ]; then
    echo "Refusing to invalidate $dmg.sha256" >&2
    exit 1
fi

contents="$bundle/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources" "$stage/AppIcon.iconset"
install -m 644 "$app_dir/Info.plist" "$contents/Info.plist"
install -m 755 "$binary" "$contents/MacOS/orbita-app"
xcrun swift "$app_dir/icon.swift" "$stage/AppIcon.iconset"
# Compare the embedded artwork with the 64px representation going into the ICNS.
# Premultiplied sRGB ignores invisible RGB, and a small mean error allows rasterizer drift.
xcrun swift - "$app_dir/assets/icons/orbita.png" "$stage/AppIcon.iconset/icon_32x32@2x.png" <<'SWIFT'
import CoreImage
import Foundation

let context = CIContext()
func pixels(_ path: String) -> [UInt8] {
    guard let image = CIImage(contentsOf: URL(fileURLWithPath: path)),
          image.extent.size == CGSize(width: 64, height: 64) else {
        fputs("Expected a 64x64 icon at \(path)\n", stderr)
        exit(1)
    }
    var rgba = [UInt8](repeating: 0, count: 64 * 64 * 4)
    context.render(image, toBitmap: &rgba, rowBytes: 64 * 4, bounds: image.extent,
                   format: .RGBA8, colorSpace: CGColorSpace(name: CGColorSpace.sRGB))
    return rgba
}
let embedded = pixels(CommandLine.arguments[1])
let generated = pixels(CommandLine.arguments[2])
let difference = zip(embedded, generated).reduce(0) { $0 + abs(Int($1.0) - Int($1.1)) }
if difference > embedded.count {
    fputs("Stale assets/icons/orbita.png. Regenerate it from icon.swift's icon_32x32@2x.png and rebuild.\n", stderr)
    exit(1)
}
SWIFT
iconutil -c icns "$stage/AppIcon.iconset" -o "$contents/Resources/AppIcon.icns"
sh "$app_dir/packaging/stage-runtime.sh" "$contents/Resources/runtime"
python3 -I -B "$app_dir/packaging/rust-notices.py" "$contents/Resources/Notices"
cp "$root/LICENSE" "$contents/Resources/Notices/orbita-LICENSE.txt"
cp "$app_dir/packaging/prism-ui-0.5.0-MIT.txt" "$app_dir/packaging/gpui-kit-0.13.0-Apache-2.0.txt" "$contents/Resources/Notices/"
codesign --force --sign - --timestamp=none "$bundle"
codesign --verify --strict "$bundle"

ln -s /Applications "$stage/image/Applications"
hdiutil create -quiet -volname 'orbita' -fs HFS+ -format UDZO \
    -srcfolder "$stage/image" "$image"
codesign --sign - --timestamp=none --identifier dev.orbita.desktop.dmg "$image"
codesign --verify --strict "$image"
hdiutil verify -quiet "$image"

if [ -d "$app" ]; then
    mv "$app" "$stage/previous.app"
fi
mv "$bundle" "$app"
mv -f "$image" "$dmg"
printf '%s\n' "$app" "$dmg"
