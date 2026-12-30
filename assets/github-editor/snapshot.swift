// General-purpose macOS WebKit HTML/CSS/SVG -> PNG snapshotter.
// Invoked via `swift - input.html output.png [width] [maxHeight]` inside an isolated temp directory (0700).
// Disables content JavaScript and blocks all external network navigations.

import AppKit
import Foundation
import WebKit

private func fail(_ code: Int32, _ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(code)
}

@MainActor
final class Snapshot: NSObject, WKNavigationDelegate {
    let view: WKWebView
    let width: Int
    let maxHeight: Int
    let outputURL: URL
    let allowedRoot: URL

    init(width: Int, maxHeight: Int, outputURL: URL, allowedRoot: URL) {
        self.width = width
        self.maxHeight = maxHeight
        self.outputURL = outputURL
        self.allowedRoot = allowedRoot

        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.defaultWebpagePreferences.allowsContentJavaScript = false

        let frame = NSRect(x: 0, y: 0, width: CGFloat(width), height: 100)
        self.view = WKWebView(frame: frame, configuration: configuration)
        super.init()
        self.view.navigationDelegate = self
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping @MainActor (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.allow)
            return
        }
        let raw = url.absoluteString.trimmingCharacters(in: .whitespacesAndNewlines)
        if raw.isEmpty || raw.caseInsensitiveCompare("about:blank") == .orderedSame {
            decisionHandler(.allow)
            return
        }
        if url.isFileURL {
            let resolved = url.standardizedFileURL.resolvingSymlinksInPath().path
            let root = allowedRoot.standardizedFileURL.resolvingSymlinksInPath().path
            if resolved == root || resolved.hasPrefix(root.hasSuffix("/") ? root : root + "/") {
                decisionHandler(.allow)
                return
            }
        }
        decisionHandler(.cancel)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        fail(2, "WebKit navigation failed: \(error.localizedDescription)")
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        fail(2, "WebKit provisional navigation failed: \(error.localizedDescription)")
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        // Measure actual rendered content height (not the viewport height).
        let measureScript = """
        (() => {
            const body = document.body;
            const doc = document.documentElement;
            if (!body) return Math.ceil(doc ? doc.scrollHeight : 0);
            const bodyRect = body.getBoundingClientRect();
            const range = document.createRange();
            range.selectNodeContents(body);
            const rangeRect = range.getBoundingClientRect();
            const style = getComputedStyle(body);
            const padBottom = parseFloat(style.paddingBottom) || 0;
            const marginBottom = parseFloat(style.marginBottom) || 0;
            const measured = Math.max(
                body.scrollHeight,
                Math.ceil(bodyRect.bottom),
                Math.ceil(rangeRect.bottom + padBottom + marginBottom)
            );
            return Math.ceil(measured);
        })()
        """
        webView.evaluateJavaScript(measureScript) { value, error in
            if let error = error {
                fail(3, "Failed to measure document height: \(error.localizedDescription)")
            }
            guard let rawHeight = (value as? NSNumber)?.intValue, rawHeight > 0 else {
                fail(3, "Rendered document height is zero or invalid.")
            }
            let clampedHeight = min(rawHeight, self.maxHeight)
            guard (1...self.maxHeight).contains(clampedHeight) else {
                fail(3, "Rendered document height \(clampedHeight) is outside 1...\(self.maxHeight).")
            }

            let targetSize = NSSize(width: CGFloat(self.width), height: CGFloat(clampedHeight))
            if webView.frame.size != targetSize {
                webView.setFrameSize(targetSize)
                webView.layoutSubtreeIfNeeded()
                RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.05))
            }

            let options = WKSnapshotConfiguration()
            options.rect = NSRect(origin: .zero, size: targetSize)
            options.snapshotWidth = NSNumber(value: self.width)

            webView.takeSnapshot(with: options) { image, snapshotError in
                if let snapshotError = snapshotError {
                    fail(4, "WebKit snapshot failed: \(snapshotError.localizedDescription)")
                }
                guard let source = image?.tiffRepresentation,
                      let bitmap = NSBitmapImageRep(data: source),
                      let pngData = bitmap.representation(using: .png, properties: [:]) else {
                    fail(4, "Failed to encode snapshot as PNG.")
                }
                do {
                    try pngData.write(to: self.outputURL, options: .atomic)
                    exit(0)
                } catch {
                    fail(5, "Failed to write PNG output: \(error.localizedDescription)")
                }
            }
        }
    }
}

func parsePositiveInt(_ raw: String, name: String, min minVal: Int, max maxVal: Int) -> Int {
    guard let parsed = Int(raw), (minVal...maxVal).contains(parsed) else {
        fail(1, "Invalid \(name) '\(raw)'; expected integer in \(minVal)...\(maxVal).")
    }
    return parsed
}

try MainActor.assumeIsolated {
    let args = CommandLine.arguments
    if args.count < 3 || args.count > 5 {
        fail(1, "Usage: swift - <input.html> <output.png> [width] [maxHeight]")
    }

    let inputPath = args[1]
    let outputPath = args[2]
    let width = args.count >= 4 ? parsePositiveInt(args[3], name: "width", min: 320, max: 1800) : 1200
    let maxHeight = args.count >= 5 ? parsePositiveInt(args[4], name: "maxHeight", min: 200, max: 4000) : 2400

    let cwdURL = URL(fileURLWithPath: FileManager.default.currentDirectoryPath, isDirectory: true)
    let inputURL = URL(fileURLWithPath: inputPath, relativeTo: cwdURL).standardizedFileURL
    let outputURL = URL(fileURLWithPath: outputPath, relativeTo: cwdURL).standardizedFileURL

    let html: String
    do {
        html = try String(contentsOf: inputURL, encoding: .utf8)
    } catch {
        fail(1, "Failed to read input HTML '\(inputPath)': \(error.localizedDescription)")
    }

    let app = NSApplication.shared
    app.setActivationPolicy(.prohibited)
    let snapshot = Snapshot(width: width, maxHeight: maxHeight, outputURL: outputURL, allowedRoot: cwdURL)
    snapshot.view.loadHTMLString(html, baseURL: nil)
    withExtendedLifetime(snapshot) {
        app.run()
    }
}
