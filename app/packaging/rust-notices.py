"""Collect release dependency evidence from locked local archives without extraction."""

import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
TARGET = 'aarch64-apple-darwin'
REGISTRY = 'registry+https://github.com/rust-lang/crates.io-index'
LEGAL = re.compile(r'(^|[._-])(licen[cs]es?|copying|copyrights?|notices?|unlicense|authors|third.party|patents)([._-]|$)', re.I)
HEADER = re.compile(rb'^[ \t/*#!;-]*(?:copyright\s+(?:\(c\)|[0-9]|\xc2\xa9)|SPDX-FileCopyrightText:)[^\r\n]*', re.I | re.M)

# Verbatim supplemental notice from the supplied prototype's lucide-license.txt.
PROTOTYPE = '''ISC License

Copyright (c) 2026 Lucide Icons and Contributors

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

---

The following Lucide icons are derived from the Feather project:

airplay, alert-circle, alert-octagon, alert-triangle, aperture, arrow-down-circle, arrow-down-left, arrow-down-right, arrow-down, arrow-left-circle, arrow-left, arrow-right-circle, arrow-right, arrow-up-circle, arrow-up-left, arrow-up-right, arrow-up, at-sign, calendar, cast, check, chevron-down, chevron-left, chevron-right, chevron-up, chevrons-down, chevrons-left, chevrons-right, chevrons-up, circle, clipboard, clock, code, columns, command, compass, corner-down-left, corner-down-right, corner-left-down, corner-left-up, corner-right-down, corner-right-up, corner-up-left, corner-up-right, crosshair, database, divide-circle, divide-square, dollar-sign, download, external-link, feather, frown, hash, headphones, help-circle, info, italic, key, layout, life-buoy, link-2, link, loader, lock, log-in, log-out, maximize, meh, minimize, minimize-2, minus-circle, minus-square, minus, monitor, moon, more-horizontal, more-vertical, move, music, navigation-2, navigation, octagon, pause-circle, percent, plus-circle, plus-square, plus, power, radio, rss, search, server, share, shopping-bag, sidebar, smartphone, smile, square, table-2, tablet, target, terminal, trash-2, trash, triangle, tv, type, upload, x-circle, x-octagon, x-square, x, zoom-in, zoom-out

The MIT License (MIT) (for the icons listed above)

Copyright (c) 2013-present Cole Bemis

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
'''


def cargo(command, *args):
    return subprocess.check_output(['cargo', command, '--locked', '--offline', *args], cwd=ROOT, text=True)


def packages():
    lock = tomllib.loads((ROOT / 'Cargo.lock').read_text())['package']
    checksums = {(p['name'], p['version']): p['checksum'] for p in lock if p.get('source') == REGISTRY}
    metadata = json.loads(cargo('metadata', '--format-version', '1', '--filter-platform', TARGET))
    tree = cargo('tree', '--target', TARGET, '-p', 'orbita-app', '-e', 'normal,no-proc-macro', '--prefix', 'none')
    selected = {tuple(line.split()[:2]) for line in tree.splitlines()}
    for pkg in metadata['packages']:
        key = pkg['name'], 'v' + pkg['version']
        if key not in selected:
            continue
        selected.remove(key)
        if pkg['id'] in metadata['workspace_members']:
            continue
        if pkg['source'] != REGISTRY:
            sys.exit(f'Unsupported source for {key}')
        directory = Path(pkg['manifest_path']).parent
        archive = directory.parents[2] / 'cache' / directory.parent.name / (directory.name + '.crate')
        data = archive.read_bytes()
        checksum = checksums[pkg['name'], pkg['version']]
        if hashlib.sha256(data).hexdigest() != checksum:
            sys.exit(f'Cargo.lock checksum mismatch for {archive.name}')
        yield pkg, data, checksum
    if selected:
        sys.exit(f'Unresolved Cargo tree entries: {sorted(selected)}')


def collect(pkg, data):
    files = {}
    headers = set()
    prefix = f"{pkg['name']}-{pkg['version']}/"
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz') as archive:
        for entry in archive:
            if not entry.isfile():
                continue
            path = entry.name.removeprefix(prefix)
            body = archive.extractfile(entry).read()
            if b'\0' in body:
                continue
            parts = path.split('/')
            legal_dir = any(part.lower() in ('licenses', 'licences', 'notices', 'third_party_notices') for part in parts[:-1])
            if path == pkg['license_file'] or legal_dir or (LEGAL.search(parts[-1]) and not path.endswith('.rs')):
                try:
                    body.decode('utf-8')
                except UnicodeDecodeError:
                    # rav1e's patent grant uses Windows punctuation.
                    body = body.decode('cp1252').encode()
                files[path] = body
            elif entry.name == 'mac-0.1.1/README.md':
                # Author and license options only. Keep this release in manual review.
                files[path] = body
            elif path.lower().startswith('readme') and b'permission is hereby granted' in body.lower():
                files[path] = body
            else:
                headers.update(line.strip() for line in HEADER.findall(body))
    return files, sorted(headers)


def main(output):
    output.mkdir()
    icons = ROOT / 'app/assets/icons'
    (output / 'Lucide-LICENSE.txt').write_bytes((icons / 'LICENSE').read_bytes())
    (output / 'Lucide-Feather.txt').write_bytes(PROTOTYPE.encode())
    supplements = ROOT / 'app/packaging/rust-supplements'
    index = tomllib.loads((supplements / 'index.toml').read_text())
    used = set()
    included = {}
    gaps = []
    count = 0
    with (output / 'Rust.txt').open('wb') as notices:
        for pkg, data, checksum in packages():
            count += 1
            name = f"{pkg['name']}-{pkg['version']}"
            files, headers = collect(pkg, data)
            notices.write(f"\n===== {name} | {pkg['license']} | SHA-256 {checksum} =====\n".encode())
            if name == 'mac-0.1.1' or not any(re.search('licen[cs]e|copying|readme', path, re.I) for path in files):
                references = index['packages'].get(name, [])
                if references:
                    used.update(references)
                    notices.write(f"Supplemental notices: {', '.join(references)}\n".encode())
                if name == 'mac-0.1.1':
                    gaps.append(f"{name}  {pkg['license']}  {pkg['repository']}  No standalone upstream license text.")
                elif not references:
                    gaps.append(f"{name}  {pkg['license']}  {pkg['repository'] or ''}")
            for path, body in sorted(files.items()):
                included.setdefault(hashlib.sha256(body).hexdigest(), f'{name}/{path}')
                notices.write(f'\n--- {path} ---\n'.encode() + body + b'\n')
            if headers:
                notices.write(b'\nAdditional source attribution lines\n' + b'\n'.join(headers) + b'\n')
            if name == 'option-ext-0.2.0':
                (output / (name + '.crate')).write_bytes(data)
                (output / 'MPL-2.0.txt').write_bytes(files['LICENSE.txt'])
        for file in sorted(used):
            digest = index['texts'][file]
            notices.write(f'\n--- Supplemental notice: {file} | SHA-256 {digest} ---\n'.encode())
            if '/' in file:
                if included.get(digest) != file:
                    sys.exit(f'Missing or mismatched archive notice: {file}')
                notices.write(f'See {included[digest]} above.\n'.encode())
                continue
            separate = file in ('prism-ui-0.5.0-MIT.txt', 'gpui-kit-0.13.0-Apache-2.0.txt')
            body = ((supplements.parent if separate else supplements) / file).read_bytes()
            if hashlib.sha256(body).hexdigest() != digest:
                sys.exit(f'Supplemental notice checksum mismatch: {file}')
            if separate:
                notices.write(f'See accompanying {file}.\n'.encode())
            elif digest in included:
                notices.write(f'See {included[digest]} above.\n'.encode())
            else:
                notices.write(body + b'\n')
    if not (output / 'MPL-2.0.txt').exists():
        sys.exit('Review option-ext source distribution after dependency changes')
    (output / 'README.txt').write_text(
        'The complete unmodified source of option-ext 0.2.0 is included here under MPL 2.0.\n'
        'Copy option-ext-0.2.0.crate to a writable folder and run tar -xzf option-ext-0.2.0.crate there.\n'
        'See MPL-2.0.txt for the license. Lucide and Feather notices accompany the icon assets.\n\n'
        f'Rust.txt covers {count} crates in the normal Apple silicon dependency tree.\n'
        'Supplemental notices are indexed at the end of Rust.txt. Review upstream terms before release.\n'
        f'Packages requiring license text review: {len(gaps)}.\n'
        + ''.join(line + '\n' for line in gaps), encoding='utf-8')
    print(f'Collected {count} Rust packages, license text review pending for {len(gaps)}', file=sys.stderr)


if __name__ == '__main__':
    main(Path(sys.argv[1]))
