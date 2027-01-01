// Throwaway: the desktop of a Mac, seen and operated by a script. Every call prints one JSON value.
import AppKit
import ApplicationServices
import QuartzCore

let interface = "app.meldow.test.ui"
let source = CGEventSource(stateID: .hidSystemState)

/// Only what JSON can write.
func plain(_ value: Any) -> Any {
    if let map = value as? [String: Any] { return map.mapValues(plain) }
    if let list = value as? [Any] { return list.map(plain) }
    if let text = value as? String { return text }
    if let number = value as? NSNumber, number.doubleValue.isFinite { return number }
    return "\(value)"
}

func say(_ value: Any) {
    let data = try! JSONSerialization.data(withJSONObject: plain(value), options: [.sortedKeys, .fragmentsAllowed])
    print(String(decoding: data, as: UTF8.self))
}

func program(_ pid: pid_t) -> String {
    var buffer = [CChar](repeating: 0, count: 4096)
    return proc_pidpath(pid, &buffer, UInt32(buffer.count)) > 0 ? String(cString: buffer) : ""
}

/// The name of the bundle a program runs from.
func file(_ path: String) -> String {
    let parts = path.components(separatedBy: "/Contents/MacOS/")
    return URL(fileURLWithPath: parts[0]).lastPathComponent
}

struct Shown {
    var number: Int
    var pid: pid_t
    var path: String
    var title: String
    var frame: CGRect
    var layer: Int
    var onscreen: Bool
    var viewer: Bool { path.contains("/viewers/") }
    var told: [String: Any] {
        ["n": number, "pid": Int(pid), "of": file(path), "title": title, "layer": layer, "onscreen": onscreen,
         "frame": [frame.minX, frame.minY, frame.width, frame.height].map { Int($0.rounded()) }]
    }
}

/// The windows of Meldow's interface programs, front to back.
func windows(_ options: CGWindowListOption) -> [Shown] {
    let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] ?? []
    return list.compactMap { entry in
        guard let pid = (entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
              let number = (entry[kCGWindowNumber as String] as? NSNumber)?.intValue,
              let bounds = entry[kCGWindowBounds as String] as? NSDictionary,
              let frame = CGRect(dictionaryRepresentation: bounds as CFDictionary), frame.width > 60, frame.height > 60 else { return nil }
        let path = program(pid)
        guard path.contains("/viewers/") || path.contains("Meldow Test.app/Contents/") else { return nil }
        return Shown(number: number, pid: pid, path: path, title: entry[kCGWindowName as String] as? String ?? "",
                     frame: frame, layer: (entry[kCGWindowLayer as String] as? NSNumber)?.intValue ?? 0,
                     onscreen: (entry[kCGWindowIsOnscreen as String] as? NSNumber)?.boolValue ?? false)
    }
}

func value(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    var value: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
}
func text(_ element: AXUIElement, _ name: String) -> String { value(element, name) as? String ?? "" }
func children(_ element: AXUIElement) -> [AXUIElement] { value(element, kAXChildrenAttribute) as? [AXUIElement] ?? [] }
func area(_ element: AXUIElement) -> CGRect {
    var point = CGPoint.zero
    var size = CGSize.zero
    if let at = value(element, kAXPositionAttribute) { AXValueGetValue(at as! AXValue, .cgPoint, &point) }
    if let extent = value(element, kAXSizeAttribute) { AXValueGetValue(extent as! AXValue, .cgSize, &size) }
    return CGRect(origin: point, size: size)
}

func tiles() -> [AXUIElement] {
    guard let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first else { return [] }
    return children(AXUIElementCreateApplication(dock.processIdentifier)).flatMap(children)
}

func state() -> [String: Any] {
    let front = NSWorkspace.shared.frontmostApplication
    let running = NSWorkspace.shared.runningApplications.filter { $0.bundleIdentifier == interface }
    let at = CGEvent(source: nil)!.location
    let known: Set = ["Finder", "Launchpad", "Safari", "Messages", "Mail", "Maps", "Photos", "FaceTime", "Calendar", "Contacts",
                      "Reminders", "Notes", "Freeform", "TV", "Music", "News", "App Store", "System Settings", "Downloads", "Trash", ""]
    return [
        "front": front.map { $0.bundleURL?.lastPathComponent ?? $0.localizedName ?? "?" } ?? "",
        "programs": running.map { ["pid": Int($0.processIdentifier), "name": $0.localizedName ?? "", "of": $0.bundleURL?.lastPathComponent ?? "",
                                   "policy": $0.activationPolicy.rawValue, "active": $0.isActive, "hidden": $0.isHidden] as [String: Any] },
        "windows": windows([.optionAll, .excludeDesktopElements]).map(\.told),
        "in_the_dock": tiles().map { text($0, kAXTitleAttribute) }.filter { !known.contains($0) },
        "pointer": [Int(at.x), Int(at.y)],
        "screen": [Int(CGDisplayBounds(CGMainDisplayID()).width), Int(CGDisplayBounds(CGMainDisplayID()).height)],
    ]
}

func mouse(_ type: CGEventType, _ at: CGPoint) {
    let event = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: at, mouseButton: .left)!
    if type != .mouseMoved { event.setIntegerValueField(.mouseEventClickState, value: 1) }
    event.post(tap: .cghidEventTap)
    usleep(8000)
}

/// As a hand moves it, in steps.
func move(_ to: CGPoint) {
    let from = CGEvent(source: nil)!.location
    let steps = max(1, Int(hypot(to.x - from.x, to.y - from.y) / 25))
    for n in 1...steps {
        let part = CGFloat(n) / CGFloat(steps)
        mouse(.mouseMoved, CGPoint(x: from.x + (to.x - from.x) * part, y: from.y + (to.y - from.y) * part))
    }
}

func click(_ at: CGPoint) {
    move(at)
    usleep(150_000)
    mouse(.leftMouseDown, at)
    usleep(60_000)
    mouse(.leftMouseUp, at)
}

func key(_ code: CGKeyCode, _ down: Bool, _ flags: CGEventFlags) {
    let event = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)!
    event.flags = flags
    event.post(tap: .cghidEventTap)
    usleep(50_000)
}

func press(command code: CGKeyCode) {
    key(55, true, .maskCommand)
    key(code, true, .maskCommand)
    key(code, false, .maskCommand)
    key(55, false, [])
}

/// Moves the pointer along a figure of eight, then rests, and watches how the window that hangs on it follows.
func follow(_ turns: Double, _ seconds: Double, _ known: Set<Int>) -> Any {
    let center = CGEvent(source: nil)!.location
    let start = CACurrentMediaTime()
    var moved = -1.0
    var first: Double?
    var samples: [(Double, Double, Double)] = []
    var last: Shown?
    while true {
        let t = CACurrentMediaTime() - start
        if t > seconds + 0.6 { break }
        if t - moved >= 0.008 {
            moved = t
            let angle = t < seconds ? 2 * Double.pi * turns * t : 0
            let at = CGPoint(x: center.x + 180 * sin(angle), y: center.y + 70 * sin(2 * angle))
            CGEvent(mouseEventSource: source, mouseType: .mouseMoved, mouseCursorPosition: at, mouseButton: .left)!
                .post(tap: .cghidEventTap)
        }
        if let window = windows([.optionOnScreenOnly, .excludeDesktopElements])
            .first(where: { $0.viewer && !known.contains($0.number) && $0.frame.width > 200 }) {
            if first == nil { first = t }
            last = window
            let at = CGEvent(source: nil)!.location
            samples.append((t, Double(at.x - window.frame.minX), Double(at.y - window.frame.minY)))
        }
        usleep(2000)
    }
    guard let window = last, let from = first, let rest = samples.last else { return ["window": "never visible"] }
    let lags = samples.filter { $0.0 > from + 0.1 && $0.0 < seconds }.map { hypot($0.1 - rest.1, $0.2 - rest.2) }.sorted()
    func share(_ part: Double) -> Double { lags.isEmpty ? -1 : lags[min(lags.count - 1, Int(Double(lags.count) * part))] }
    return ["visible_after_ms": Int(from * 1000), "fastest_points_per_s": Int(180 * 2 * Double.pi * turns), "samples": samples.count,
            "behind": ["half": share(0.5), "p95": share(0.95), "worst": lags.last ?? -1],
            "grip": [rest.1, rest.2], "window": window.told] as [String: Any]
}

/// The button with this label in the windows of a program. The page of a web view answers late the first time.
func button(_ of: String, _ label: String) -> AXUIElement? {
    let programs = NSWorkspace.shared.runningApplications.filter { $0.bundleURL?.lastPathComponent == of + ".app" }
    func find(_ element: AXUIElement, _ depth: Int) -> AXUIElement? {
        if depth > 30 { return nil }
        let role = text(element, kAXRoleAttribute)
        if role == kAXButtonRole, [kAXTitleAttribute, kAXDescriptionAttribute].contains(where: { text(element, $0) == label }) {
            return element
        }
        for child in children(element) {
            if role == kAXButtonRole, text(child, kAXValueAttribute) == label { return element }
            if let found = find(child, depth + 1) { return found }
        }
        return nil
    }
    for _ in 0..<12 {
        for program in programs {
            let app = AXUIElementCreateApplication(program.processIdentifier)
            for window in value(app, kAXWindowsAttribute) as? [AXUIElement] ?? [] {
                if let found = find(window, 0) { return found }
            }
        }
        usleep(250_000)
    }
    return nil
}

let words = CommandLine.arguments
func number(_ index: Int) -> Double { Double(words[index]) ?? 0 }
switch words.count > 1 ? words[1] : "" {
case "state": say(state())
case "move": move(CGPoint(x: number(2), y: number(3))); say("moved")
case "edge": // the middle of the lower edge, where a bar comes up
    let screen = CGDisplayBounds(CGMainDisplayID())
    move(CGPoint(x: screen.midX, y: screen.maxY - 60))
    move(CGPoint(x: screen.midX, y: screen.maxY - 1))
    say("at the edge")
case "place": // the windows of a program to this point
    for program in NSWorkspace.shared.runningApplications where program.bundleURL?.lastPathComponent == words[2] + ".app" {
        let app = AXUIElementCreateApplication(program.processIdentifier)
        for window in value(app, kAXWindowsAttribute) as? [AXUIElement] ?? [] {
            var at = CGPoint(x: number(3), y: number(4))
            if let to = AXValueCreate(.cgPoint, &at) { AXUIElementSetAttributeValue(window, kAXPositionAttribute as CFString, to) }
        }
    }
    say("placed")
case "click": click(CGPoint(x: number(2), y: number(3))); say("clicked")
case "command": press(command: CGKeyCode(number(2))); say("pressed")
case "switch": // Command+Tab, once
    press(command: 48)
    say("switched")
case "follow": say(follow(number(2), number(3), Set(words.dropFirst(4).compactMap { Int($0) })))
case "title": // onto the title bar of the front window of a program, beside its picture
    if let window = windows([.optionOnScreenOnly, .excludeDesktopElements]).first(where: { $0.told["of"] as? String == words[2] + ".app" }) {
        move(CGPoint(x: window.frame.midX, y: window.frame.minY + 14))
        say(window.told)
    } else { say("no such window") }
case "tile": // a click on an entry of the Dock
    if let tile = tiles().first(where: { text($0, kAXTitleAttribute) == words[2] }) {
        let place = area(tile)
        let at = CGPoint(x: place.midX, y: place.midY)
        let below = windows([.optionOnScreenOnly, .excludeDesktopElements]).first { $0.viewer && $0.frame.contains(at) }
        click(at)
        say(["at": [place.midX, place.midY], "over": below.map(\.told) ?? [:]] as [String: Any])
    } else { say("not in the Dock") }
case "button":
    if let found = button(words[2], words[3]) {
        let place = area(found)
        let done = AXUIElementPerformAction(found, kAXPressAction as CFString)
        say(["at": [place.midX, place.midY], "pressed": done == .success] as [String: Any])
    } else { say("no such button") }
default: say("what?")
}
