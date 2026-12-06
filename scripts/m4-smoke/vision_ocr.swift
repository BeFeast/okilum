import AppKit
import CoreGraphics
import Foundation
import Vision

// Minimal macOS helper for Vision OCR, window discovery, and TCC permission checks.
// Modes:
//   --check-permissions
//   --find-window <bundle_id_or_name>
//   --ocr <image_path> [--crop x,y,w,h]

struct OCRLine: Codable {
    let text: String
    let x: Double
    let y: Double
    let w: Double
    let h: Double
    let confidence: Float
}

struct WindowInfoOut: Codable {
    let found: Bool
    let window_id: Int?
    let pid: Int?
    let owner: String?
    let title: String?
    let x: Double?
    let y: Double?
    let w: Double?
    let h: Double?
}

struct PermissionsOut: Codable {
    let accessibility: Bool
    let screen_recording: Bool
}

func emitJSON<T: Encodable>(_ value: T) {
    let enc = JSONEncoder()
    if let data = try? enc.encode(value), let s = String(data: data, encoding: .utf8) {
        print(s)
    }
}

func checkPermissions() {
    let ax = AXIsProcessTrusted()
    let sr: Bool
    if #available(macOS 10.15, *) {
        sr = CGPreflightScreenCaptureAccess()
    } else {
        sr = true
    }
    emitJSON(PermissionsOut(accessibility: ax, screen_recording: sr))
}

func findWindow(target: String) {
    let opts: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    guard let list = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] else {
        emitJSON(WindowInfoOut(found: false, window_id: nil, pid: nil, owner: nil, title: nil, x: nil, y: nil, w: nil, h: nil))
        return
    }
    let needle = target.lowercased()
    var best: [String: Any]? = nil
    var bestArea: Double = -1.0

    for entry in list {
        let owner = (entry[kCGWindowOwnerName as String] as? String) ?? ""
        let layer = (entry[kCGWindowLayer as String] as? Int) ?? 0
        if layer != 0 { continue }
        if !owner.lowercased().contains(needle) { continue }
        guard let bounds = entry[kCGWindowBounds as String] as? [String: Any] else { continue }
        let w = (bounds["Width"] as? Double) ?? 0.0
        let h = (bounds["Height"] as? Double) ?? 0.0
        if w < 100 || h < 100 { continue }
        let area = w * h
        if area > bestArea {
            bestArea = area
            best = entry
        }
    }

    if let entry = best,
       let bounds = entry[kCGWindowBounds as String] as? [String: Any] {
        let wid = entry[kCGWindowNumber as String] as? Int
        let pid = entry[kCGWindowOwnerPID as String] as? Int
        let owner = entry[kCGWindowOwnerName as String] as? String
        let title = entry[kCGWindowName as String] as? String
        let x = bounds["X"] as? Double
        let y = bounds["Y"] as? Double
        let w = bounds["Width"] as? Double
        let h = bounds["Height"] as? Double
        emitJSON(WindowInfoOut(found: true, window_id: wid, pid: pid, owner: owner, title: title, x: x, y: y, w: w, h: h))
    } else {
        emitJSON(WindowInfoOut(found: false, window_id: nil, pid: nil, owner: nil, title: nil, x: nil, y: nil, w: nil, h: nil))
    }
}

func runOCR(path: String, crop: [Double]?) {
    let url = URL(fileURLWithPath: path)
    guard let nsImage = NSImage(contentsOf: url) else {
        fputs("Failed to load image: \(path)\n", stderr)
        exit(2)
    }
    var rect = CGRect(origin: .zero, size: nsImage.size)
    guard var cgImage = nsImage.cgImage(forProposedRect: &rect, context: nil, hints: nil) else {
        fputs("Failed to convert image to CGImage\n", stderr)
        exit(2)
    }

    if let c = crop, c.count == 4 {
        let iw = Double(cgImage.width)
        let ih = Double(cgImage.height)
        let cx = max(0.0, min(1.0, c[0])) * iw
        let cy = max(0.0, min(1.0, c[1])) * ih
        let cw = max(0.01, min(1.0 - c[0], c[2])) * iw
        let ch = max(0.01, min(1.0 - c[1], c[3])) * ih
        let cropRect = CGRect(x: cx, y: cy, width: cw, height: ch).integral
        if let cropped = cgImage.cropping(to: cropRect) {
            cgImage = cropped
        }
    }

    var results: [OCRLine] = []
    let request = VNRecognizeTextRequest { req, err in
        if let err = err {
            fputs("Vision OCR error: \(err)\n", stderr)
            exit(3)
        }
        guard let obs = req.results as? [VNRecognizedTextObservation] else { return }
        for item in obs {
            guard let top = item.topCandidates(1).first else { continue }
            let box = item.boundingBox
            // Vision origin is bottom-left; convert y to top-left normalized coordinates.
            let topY = 1.0 - (Double(box.origin.y) + Double(box.size.height))
            results.append(OCRLine(
                text: top.string,
                x: Double(box.origin.x),
                y: topY,
                w: Double(box.size.width),
                h: Double(box.size.height),
                confidence: top.confidence
            ))
        }
    }
    request.recognitionLevel = .accurate
    // Preserve raw punctuation/backticks (e.g. ``) without autocorrection.
    request.usesLanguageCorrection = false
    request.recognitionLanguages = ["en-US", "ru-RU"]

    let handler = VNImageRequestHandler(cgImage: cgImage, options: [:])
    do {
        try handler.perform([request])
    } catch {
        fputs("Vision perform error: \(error)\n", stderr)
        exit(3)
    }

    results.sort { a, b in
        if abs(a.y - b.y) > 0.008 {
            return a.y < b.y
        }
        return a.x < b.x
    }
    emitJSON(results)
}

func cropAndSave(srcPath: String, dstPath: String, crop: [Double]) {
    let url = URL(fileURLWithPath: srcPath)
    guard let nsImage = NSImage(contentsOf: url) else {
        fputs("Failed to load image: \(srcPath)\n", stderr)
        exit(2)
    }
    var rect = CGRect(origin: .zero, size: nsImage.size)
    guard let cgImage = nsImage.cgImage(forProposedRect: &rect, context: nil, hints: nil) else {
        fputs("Failed to convert image to CGImage\n", stderr)
        exit(2)
    }
    let iw = Double(cgImage.width)
    let ih = Double(cgImage.height)
    let cx = max(0.0, min(1.0, crop[0])) * iw
    let cy = max(0.0, min(1.0, crop[1])) * ih
    let cw = max(0.01, min(1.0 - crop[0], crop[2])) * iw
    let ch = max(0.01, min(1.0 - crop[1], crop[3])) * ih
    let cropRect = CGRect(x: cx, y: cy, width: cw, height: ch).integral
    guard let cropped = cgImage.cropping(to: cropRect) else {
        fputs("Crop failed\n", stderr)
        exit(2)
    }
    let rep = NSBitmapImageRep(cgImage: cropped)
    guard let png = rep.representation(using: .png, properties: [:]) else {
        fputs("PNG encode failed\n", stderr)
        exit(2)
    }
    do {
        try png.write(to: URL(fileURLWithPath: dstPath))
    } catch {
        fputs("Failed to write PNG: \(error)\n", stderr)
        exit(2)
    }
}

struct TreeSelectionOut: Codable {
    let selection_pixels: Int
    let width: Int
    let height: Int
}

func findWindowByPID(targetPID: Int) {
    let opts: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    guard let list = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] else {
        emitJSON(WindowInfoOut(found: false, window_id: nil, pid: nil, owner: nil, title: nil, x: nil, y: nil, w: nil, h: nil))
        return
    }
    var best: [String: Any]? = nil
    var bestArea: Double = -1.0

    for entry in list {
        let pid = (entry[kCGWindowOwnerPID as String] as? Int) ?? -1
        let layer = (entry[kCGWindowLayer as String] as? Int) ?? 0
        if pid != targetPID || layer != 0 { continue }
        guard let bounds = entry[kCGWindowBounds as String] as? [String: Any] else { continue }
        let w = (bounds["Width"] as? Double) ?? 0.0
        let h = (bounds["Height"] as? Double) ?? 0.0
        if w < 100 || h < 100 { continue }
        let area = w * h
        if area > bestArea {
            bestArea = area
            best = entry
        }
    }

    if let entry = best,
       let bounds = entry[kCGWindowBounds as String] as? [String: Any] {
        emitJSON(WindowInfoOut(
            found: true,
            window_id: entry[kCGWindowNumber as String] as? Int,
            pid: entry[kCGWindowOwnerPID as String] as? Int,
            owner: entry[kCGWindowOwnerName as String] as? String,
            title: entry[kCGWindowName as String] as? String,
            x: bounds["X"] as? Double,
            y: bounds["Y"] as? Double,
            w: bounds["Width"] as? Double,
            h: bounds["Height"] as? Double
        ))
    } else {
        emitJSON(WindowInfoOut(found: false, window_id: nil, pid: nil, owner: nil, title: nil, x: nil, y: nil, w: nil, h: nil))
    }
}

func countTreeSelectionPixels(path: String, crop: [Double]?) {
    let url = URL(fileURLWithPath: path)
    guard let nsImage = NSImage(contentsOf: url) else {
        fputs("Failed to load image: \(path)\n", stderr)
        exit(2)
    }
    var rect = CGRect(origin: .zero, size: nsImage.size)
    guard var cgImage = nsImage.cgImage(forProposedRect: &rect, context: nil, hints: nil) else {
        fputs("Failed to convert image to CGImage\n", stderr)
        exit(2)
    }
    if let c = crop, c.count == 4 {
        let iw = Double(cgImage.width)
        let ih = Double(cgImage.height)
        let cx = max(0.0, min(1.0, c[0])) * iw
        let cy = max(0.0, min(1.0, c[1])) * ih
        let cw = max(0.01, min(1.0 - c[0], c[2])) * iw
        let ch = max(0.01, min(1.0 - c[1], c[3])) * ih
        let cropRect = CGRect(x: cx, y: cy, width: cw, height: ch).integral
        if let cropped = cgImage.cropping(to: cropRect) {
            cgImage = cropped
        }
    }

    let w = cgImage.width
    let h = cgImage.height
    let bytesPerRow = w * 4
    var buf = [UInt8](repeating: 0, count: h * bytesPerRow)
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    guard let ctx = CGContext(
        data: &buf,
        width: w,
        height: h,
        bitsPerComponent: 8,
        bytesPerRow: bytesPerRow,
        space: colorSpace,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else {
        fputs("Failed to create CGContext\n", stderr)
        exit(2)
    }
    ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: w, height: h))

    var blueCount = 0
    var i = 0
    let total = buf.count
    while i + 3 < total {
        let r = Int(buf[i])
        let g = Int(buf[i + 1])
        let b = Int(buf[i + 2])
        if b > 160 && (b - r) > 45 && g > 70 {
            blueCount += 1
        }
        i += 4
    }
    emitJSON(TreeSelectionOut(selection_pixels: blueCount, width: w, height: h))
}

func clickPoint(x: Double, y: Double) {
    let pt = CGPoint(x: x, y: y)
    guard let down = CGEvent(mouseEventSource: nil, mouseType: .leftMouseDown, mouseCursorPosition: pt, mouseButton: .left),
          let up = CGEvent(mouseEventSource: nil, mouseType: .leftMouseUp, mouseCursorPosition: pt, mouseButton: .left) else {
        fputs("Failed to create CGEvent\n", stderr)
        exit(2)
    }
    down.post(tap: .cghidEventTap)
    usleep(50_000)
    up.post(tap: .cghidEventTap)
}

final class ForegroundHistory: @unchecked Sendable {
    private let lock = NSLock()
    private var pids: Set<pid_t> = []

    func record(_ pid: pid_t) {
        lock.lock()
        pids.insert(pid)
        lock.unlock()
    }

    func contains(_ pid: pid_t) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return pids.contains(pid)
    }
}

func launchGateApp(_ path: String) {
    let workspace = NSWorkspace.shared
    let bundle = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
    let config = NSWorkspace.OpenConfiguration()
    config.activates = false
    config.addsToRecentItems = false
    config.createsNewApplicationInstance = true
    config.environment = ProcessInfo.processInfo.environment
    let foreground = ForegroundHistory()
    let observation = workspace.notificationCenter.addObserver(
        forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
    ) { notification in
        if let app = notification.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication {
            foreground.record(app.processIdentifier)
        }
    }
    workspace.openApplication(at: bundle, configuration: config) { app, error in
        DispatchQueue.main.async {
            guard let app, app.bundleURL?.resolvingSymlinksInPath().path == bundle.path else {
                fputs("LaunchServices did not launch the requested fixture: \(String(describing: error))\n", stderr)
                exit(3)
            }
            if foreground.contains(app.processIdentifier) ||
                app.processIdentifier == workspace.frontmostApplication?.processIdentifier {
                app.forceTerminate()
                fputs("The isolated Reader unexpectedly became foreground\n", stderr)
                exit(3)
            }
            emitJSON(app.processIdentifier)
            exit(0)
        }
    }
    withExtendedLifetime(observation) {
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 8))
    }
    fputs("Timed out starting the isolated Reader through LaunchServices\n", stderr)
    exit(3)
}

let args = CommandLine.arguments
if args.count < 2 {
    fputs("Usage: vision_ocr (--check-permissions | --find-window <name> | --find-window-pid <pid> | --ocr <png> [--crop x,y,w,h] | --crop-save <src> <dst> x,y,w,h | --tree-selection <png> [x,y,w,h] | --click <x> <y>)\n", stderr)
    exit(1)
}

switch args[1] {
case "--check-permissions":
    checkPermissions()
case "--gate-launch":
    guard args.count == 3 else { exit(2) }
    launchGateApp(args[2])
case "--gate-stop":
    guard args.count == 4, let pid = pid_t(args[2]) else { exit(2) }
    let expected = URL(fileURLWithPath: args[3], isDirectory: true).resolvingSymlinksInPath()
    if let app = NSRunningApplication(processIdentifier: pid),
       app.bundleURL?.resolvingSymlinksInPath().path == expected.path {
        app.forceTerminate()
    }
case "--gate-window":
    guard args.count == 4, let pid = Int(args[2]), let id = CGWindowID(args[3]),
          let frontmost = NSWorkspace.shared.frontmostApplication else { exit(2) }
    let windows = CGWindowListCopyWindowInfo(.optionIncludingWindow, id) as? [[String: Any]] ?? []
    let target = windows.first {
        ($0[kCGWindowNumber as String] as? UInt32) == id &&
        ($0[kCGWindowOwnerPID as String] as? Int) == pid
    }
    let background = frontmost.processIdentifier > 0 && Int(frontmost.processIdentifier) != pid
    emitJSON(["owned": target != nil, "background": background])
case "--find-window":
    let target = args.count > 2 ? args[2] : "Okilum"
    findWindow(target: target)
case "--find-window-pid":
    guard args.count > 2, let pid = Int(args[2]) else { exit(1) }
    findWindowByPID(targetPID: pid)
case "--ocr":
    guard args.count > 2 else { exit(1) }
    let imgPath = args[2]
    var crop: [Double]? = nil
    if args.count > 4 && args[3] == "--crop" {
        let parts = args[4].split(separator: ",").compactMap { Double($0) }
        if parts.count == 4 { crop = parts }
    }
    runOCR(path: imgPath, crop: crop)
case "--crop-save":
    guard args.count > 4 else { exit(1) }
    let parts = args[4].split(separator: ",").compactMap { Double($0) }
    guard parts.count == 4 else { exit(1) }
    cropAndSave(srcPath: args[2], dstPath: args[3], crop: parts)
case "--tree-selection":
    guard args.count > 2 else { exit(1) }
    var crop: [Double]? = nil
    if args.count > 3 {
        let parts = args[3].split(separator: ",").compactMap { Double($0) }
        if parts.count == 4 { crop = parts }
    }
    countTreeSelectionPixels(path: args[2], crop: crop)
case "--click":
    guard args.count > 3, let x = Double(args[2]), let y = Double(args[3]) else { exit(1) }
    clickPoint(x: x, y: y)
default:
    fputs("Unknown mode: \(args[1])\n", stderr)
    exit(1)
}
