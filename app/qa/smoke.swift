// Hosted macOS CI only. Run against the verified release bundle.
import CoreGraphics
import Foundation

// Quartz can report ownership and geometry without screen recording or AX access.
func visibleWindows() -> [[String: Any]]? {
    CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                               kCGNullWindowID) as? [[String: Any]]
}

func hasWindow(_ pid: pid_t, size: CGSize) -> Bool {
    visibleWindows()?.contains { row in
        guard row[kCGWindowOwnerPID as String] as? pid_t == pid,
              row[kCGWindowLayer as String] as? Int == 0,
              let bounds = row[kCGWindowBounds as String] as? NSDictionary,
              let frame = CGRect(dictionaryRepresentation: bounds) else { return false }
        return frame.size == size
    } == true
}

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}

func smoke(_ binary: URL, name: String, size: CGSize) throws {
    let geometry = "\(Int(size.width))x\(Int(size.height))"
    let files = FileManager.default
    let home = files.temporaryDirectory.appendingPathComponent("orbita-\(name)-\(UUID())")
    try files.createDirectory(at: home, withIntermediateDirectories: false)
    defer { try? files.removeItem(at: home) }

    let child = Process()
    child.executableURL = binary
    child.currentDirectoryURL = home
    var env = ["HOME": home.path, "TMPDIR": home.path, "ORBITA_BACKGROUND": "1",
               "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "en_US.UTF-8"]
    env["ORBITA_APP_HOME"] = home.appendingPathComponent("orbita").path
    env["ORBITA_WINDOW_SIZE"] = geometry
    child.environment = env
    try child.run()
    defer {
        if child.isRunning {
            child.terminate()
            for _ in 0..<20 where child.isRunning { Thread.sleep(forTimeInterval: 0.05) }
            if child.isRunning { kill(child.processIdentifier, SIGKILL) }
        }
        child.waitUntilExit()
    }

    let deadline = ProcessInfo.processInfo.systemUptime + 15
    var visibleSince: TimeInterval?
    while child.isRunning {
        let now = ProcessInfo.processInfo.systemUptime
        if hasWindow(child.processIdentifier, size: size) {
            // Allow startup panics after the native window is first mapped to surface.
            if let start = visibleSince, now - start >= 1, child.isRunning {
                print("PASS \(name): visible \(geometry) native window for PID \(child.processIdentifier)")
                return
            }
            if visibleSince == nil { visibleSince = now }
        } else {
            visibleSince = nil
        }
        if now >= deadline {
            throw Failure("\(name): no stable visible \(geometry) window for PID \(child.processIdentifier) within 15s")
        }
        Thread.sleep(forTimeInterval: 0.1)
    }
    let reason = child.terminationReason == .uncaughtSignal ? "signal" : "exit status"
    throw Failure("\(name): PID \(child.processIdentifier) ended early (\(reason) \(child.terminationStatus))")
}

do {
    let env = ProcessInfo.processInfo.environment
    guard env["GITHUB_ACTIONS"] == "true", env["ORBITA_SMOKE_RUNNER"] == "github-hosted" else {
        throw Failure("Native smoke requires a GitHub-hosted macOS runner")
    }
    let binary = URL(fileURLWithPath: "target/macos/orbita.app/Contents/MacOS/orbita-app")
    guard FileManager.default.isExecutableFile(atPath: binary.path) else {
        throw Failure("Missing packaged executable at \(binary.path)")
    }
    guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
          session[kCGSessionOnConsoleKey as String] as? Bool == true,
          CGDisplayIsActive(CGMainDisplayID()) != 0, visibleWindows() != nil else {
        throw Failure("No active WindowServer session")
    }
    try smoke(binary, name: "normal", size: CGSize(width: 1280, height: 800))
    try smoke(binary, name: "compact", size: CGSize(width: 1000, height: 650))
} catch {
    FileHandle.standardError.write(Data("Native smoke test failed: \(error)\n".utf8))
    exit(1)
}
