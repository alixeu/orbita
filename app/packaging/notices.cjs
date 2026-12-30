// Preserve npm's original license, copyright and notice files alongside this index.
const fs = require('node:fs');
const read = path => fs.readFileSync(path, 'utf8');
const packages = JSON.parse(read('node_modules/.package-lock.json')).packages;
console.log('Node.js 22.22.3 and bundled components — see Node-LICENSE');
for (const path of Object.keys(packages).sort()) {
    const { name, version, license, author } = JSON.parse(read(`${path}/package.json`));
    const files = fs.readdirSync(path).filter(f => /^(licen[cs]e|notice|copyright|third_party_notices)/i.test(f));
    console.log(`\n${name} ${version} (${license}) — ${path}`);
    for (const file of files) console.log(`  ${file}`);
    if (files.some(f => /^licen[cs]e/i.test(f))) continue;
    if (license === 'Apache-2.0' && name.startsWith('@aws-sdk/')) {
        console.log('  See node_modules/@aws-sdk/core/LICENSE');
    } else if (name === 'data-uri-to-buffer') {
        console.log('  See README.md');
    } else if (license === 'MIT' && author && (name.startsWith('@earendil-works/') || name === 'proxy-agent-negotiate')) {
        console.log(`Copyright (c) ${author}`);
        console.log(`Permission is hereby granted, free of charge, to any person obtaining a copy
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
SOFTWARE.`);
    } else {
        throw new Error(`Review license for ${name} ${version}`);
    }
}
