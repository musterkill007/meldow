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

func flag(_ element: AXUIElement, _ name: String) -> Bool { (value(element, name) as? NSNumber)?.boolValue ?? false }
func box(_ r: CGRect) -> [Int] { [r.minX, r.minY, r.width, r.height].map { Int($0.rounded()) } }

func running(_ name: String) -> NSRunningApplication? {
    let all = NSWorkspace.shared.runningApplications.filter { $0.bundleURL?.lastPathComponent == name + ".app" && !$0.isTerminated }
    // Meldow's service runs from the same bundle and has no windows.
    return all.first { $0.bundleIdentifier == interface } ?? all.first
}
func windows(of name: String) -> [AXUIElement] {
    guard let program = running(name) else { return [] }
    return value(AXUIElementCreateApplication(program.processIdentifier), kAXWindowsAttribute) as? [AXUIElement] ?? []
}

/// All buttons of a window with what is written on them.
func buttons(_ window: AXUIElement) -> [(String, AXUIElement)] {
    var all: [(String, AXUIElement)] = []
    func walk(_ element: AXUIElement, _ depth: Int) {
        if depth > 30 || all.count > 200 { return }
        // One that can stay pressed, as the tile of a monitor, is a check box for the system.
        if [kAXButtonRole, kAXCheckBoxRole].contains(text(element, kAXRoleAttribute)) {
            let named = [kAXTitleAttribute, kAXDescriptionAttribute].map { text(element, $0) }.first { !$0.isEmpty }
            all.append((named ?? children(element).map { text($0, kAXValueAttribute) }.joined(separator: " "), element))
        }
        for child in children(element) { walk(child, depth + 1) }
    }
    walk(window, 0)
    return all
}

/// Anything in a window that is called so, whatever the system takes it for.
func called(_ element: AXUIElement, _ words: String, _ depth: Int = 0) -> AXUIElement? {
    if depth > 30 { return nil }
    if [kAXTitleAttribute, kAXDescriptionAttribute].contains(where: { text(element, $0).contains(words) }) { return element }
    for child in children(element) {
        if let found = called(child, words, depth + 1) { return found }
    }
    return nil
}

/// A program of the interface: is it in front, where are its windows, and what does the page in them offer.
func look(_ name: String) -> Any {
    guard let program = running(name) else { return "does not run" }
    let front = NSWorkspace.shared.frontmostApplication
    return ["active": program.isActive, "hidden": program.isHidden, "front": front?.bundleURL?.lastPathComponent ?? front?.localizedName ?? "",
            "windows": windows(of: name).map {
                ["title": text($0, kAXTitleAttribute), "frame": box(area($0)), "full": flag($0, "AXFullScreen"),
                 "away": flag($0, kAXMinimizedAttribute), "buttons": buttons($0).map { $0.0 }] as [String: Any]
            }] as [String: Any]
}

/// The test card in the picture of a monitor: its magenta edge and its cyan middle.
func seen(_ file: String) -> (String, [String: Any])? {
    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: file) as CFURL, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { return nil }
    let (w, h) = (image.width, image.height)
    let context = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    context.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
    let pixels = context.data!.bindMemory(to: UInt8.self, capacity: w * h * 4)
    func magenta(_ x: Int, _ y: Int) -> Bool {
        let p = pixels + (y * w + x) * 4
        return p[0] > 170 && p[1] < 110 && p[2] > 170
    }
    func cyan(_ x: Int, _ y: Int) -> Bool {
        let p = pixels + (y * w + x) * 4
        return p[0] < 110 && p[1] > 170 && p[2] > 170
    }
    /// Where this colour is, without single spots of it.
    func place(_ colour: (Int, Int) -> Bool, _ columns: Int, _ least: Int) -> [Int]? {
        var down = [Int](repeating: 0, count: h), along = [Int](repeating: 0, count: columns)
        for y in 0..<h { for x in 0..<columns where colour(x, y) { down[y] += 1; along[x] += 1 } }
        guard let left = along.firstIndex(where: { $0 >= least }), let right = along.lastIndex(where: { $0 >= least }),
              let top = down.firstIndex(where: { $0 >= least }), let bottom = down.lastIndex(where: { $0 >= least }) else { return nil }
        return [left, top, right - left + 1, bottom - top + 1]
    }
    func share(_ all: Range<Int>, _ hit: (Int) -> Bool) -> Double { Double(all.filter(hit).count) / Double(all.count) }
    var told: [String: Any] = ["edges": [share(0..<w) { magenta($0, 0) }, share(0..<h) { magenta(w - 1, $0) },
                                         share(0..<w) { magenta($0, h - 1) }, share(0..<h) { magenta(0, $0) }]]
    if let edge = place(magenta, w, 60) {
        told["box"] = edge
        var thick = 0
        while edge[1] + thick < h, magenta(edge[0] + edge[2] / 4, edge[1] + thick) { thick += 1 }
        told["thick"] = thick
    }
    if let middle = place(cyan, w, 60) { told["middle"] = middle }
    // Where Stage Manager keeps the windows that are put aside.
    if let side = place(magenta, min(w, 300), 6) { told["side"] = side }
    return ("\(w)x\(h)", told)
}

/// What a part of a picture consists of: its most frequent colour with its share, and a number that changes with it.
func pixels(_ file: String, _ part: CGRect) -> Any {
    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: file) as CFURL, nil),
          let whole = CGImageSourceCreateImageAtIndex(source, 0, nil), let image = whole.cropping(to: part) else { return "no picture" }
    let (w, h) = (image.width, image.height)
    let context = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    context.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
    let data = context.data!.bindMemory(to: UInt8.self, capacity: w * h * 4)
    var count: [Int: Int] = [:]
    var sum: UInt64 = 14695981039346656037
    var all = 0
    for y in stride(from: 0, to: h, by: 2) {
        for x in stride(from: 0, to: w, by: 2) {
            let p = data + (y * w + x) * 4
            let red = Int(p[0]), green = Int(p[1]), blue = Int(p[2])
            let colour = red * 65536 + green * 256 + blue
            count[colour, default: 0] += 1
            sum = (sum ^ UInt64(colour)) &* 1099511628211
            all += 1
        }
    }
    guard let most = count.max(by: { $0.value < $1.value }) else { return "nothing" }
    let colour: [Int] = [most.key / 65536, most.key / 256 % 256, most.key % 256]
    return ["most": colour, "share": Double(most.value) / Double(all), "colours": count.count,
            "sum": String(sum, radix: 16)] as [String: Any]
}

/// The window that a click at this point would go to, of any program.
func under(_ at: CGPoint) -> Any {
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    for entry in list {
        guard let bounds = entry[kCGWindowBounds as String] as? NSDictionary,
              let frame = CGRect(dictionaryRepresentation: bounds as CFDictionary), frame.contains(at) else { continue }
        return ["of": entry[kCGWindowOwnerName as String] as? String ?? "", "title": entry[kCGWindowName as String] as? String ?? "",
                "layer": (entry[kCGWindowLayer as String] as? NSNumber)?.intValue ?? 0, "frame": box(frame)] as [String: Any]
    }
    return "nothing"
}

/// Command held and Tab until this program is marked, as a person does it with the list before them.
func tab(_ name: String) -> [String] {
    let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first!
    func marked() -> String? {
        let list = children(AXUIElementCreateApplication(dock.processIdentifier))
            .first { text($0, kAXSubroleAttribute) == "AXProcessSwitcherList" }
        return list.map { (value($0, kAXSelectedChildrenAttribute) as? [AXUIElement])?.first.map { text($0, kAXTitleAttribute) } ?? "nothing" }
    }
    var steps: [String] = []
    key(55, true, .maskCommand)
    while steps.count < 12 {
        key(48, true, .maskCommand)
        key(48, false, .maskCommand)
        usleep(300_000)
        let now = marked()
        steps.append(now ?? "no list")
        if now == nil || now == name { break }
    }
    key(55, false, [])
    return steps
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
case "look": say(look(words[2]))
case "where": // the place of a button by what is written on it
    let all = windows(of: words[2]).flatMap(buttons)
    if let found = all.first(where: { $0.0 == words[3] }) ?? all.first(where: { $0.0.contains(words[3]) }) {
        say(["label": found.0, "frame": box(area(found.1))] as [String: Any])
    } else if let found = windows(of: words[2]).lazy.compactMap({ called($0, words[3]) }).first {
        say(["label": text(found, kAXRoleAttribute), "frame": box(area(found))] as [String: Any])
    } else { say([String: Any]()) }
case "yellow": // the button of the system that minimizes
    let button = windows(of: words[2]).lazy.compactMap { value($0, kAXMinimizeButtonAttribute) }.first
    say(button.map { ["frame": box(area($0 as! AXUIElement))] } ?? [:])
case "seen": say(Dictionary(words.dropFirst(2).compactMap(seen), uniquingKeysWith: { a, _ in a }))
case "tab": say(tab(words[2]))
case "hide": say(running(words[2])?.hide() ?? false)
case "lay": // one window by the words in its title to this place
    guard let window = windows(of: words[2]).first(where: { text($0, kAXTitleAttribute).contains(words[3]) }) else {
        say("no such window")
        break
    }
    var at = CGPoint(x: number(4), y: number(5))
    AXUIElementSetAttributeValue(window, kAXPositionAttribute as CFString, AXValueCreate(.cgPoint, &at)!)
    say(box(area(window)))
case "pixels": say(pixels(words[2], CGRect(x: number(3), y: number(4), width: number(5), height: number(6))))
case "under": say(under(CGPoint(x: number(2), y: number(3))))
case "space": // Control and an arrow, with the flags that an arrow of a keyboard has
    let flags: CGEventFlags = [.maskControl, .maskSecondaryFn, .maskNumericPad]
    let arrow: CGKeyCode = words[2] == "left" ? 123 : 124
    key(59, true, .maskControl)
    key(arrow, true, flags)
    key(arrow, false, flags)
    key(59, false, [])
    say("pressed")
case "full", "red": // a window by the words in its title: into full screen and out of it, or its red button
    guard let window = windows(of: words[2]).first(where: { text($0, kAXTitleAttribute).contains(words[3]) }) else {
        say("no such window")
        break
    }
    if words[1] == "full" {
        let wanted = words.count > 4 && words[4] == "out" ? kCFBooleanFalse! : kCFBooleanTrue!
        say(AXUIElementSetAttributeValue(window, "AXFullScreen" as CFString, wanted) == .success)
    } else if let red = value(window, kAXCloseButtonAttribute) {
        say(AXUIElementPerformAction(red as! AXUIElement, kAXPressAction as CFString) == .success)
    } else { say("no red button") }
case "letter":
    key(0, true, [])
    key(0, false, [])
    say("typed")
case "press": // a click where the pointer is
    let at = CGEvent(source: nil)!.location
    mouse(.leftMouseDown, at)
    usleep(60_000)
    mouse(.leftMouseUp, at)
    say([Int(at.x), Int(at.y)])
case "creep": // slowly up to this point, from so far below, and a rest of so many milliseconds
    let x = number(2), top = number(3)
    var y = top + number(4)
    move(CGPoint(x: x, y: y))
    usleep(200_000)
    while y > top {
        y = max(top, y - 2)
        mouse(.mouseMoved, CGPoint(x: x, y: y))
        usleep(8000)
    }
    usleep(UInt32(number(5) * 1000))
    say("there")
case "put": // the windows of a program to this place, in this size
    for window in windows(of: words[2]) {
        var at = CGPoint(x: number(3), y: number(4)), size = CGSize(width: number(5), height: number(6))
        for _ in 0..<2 {
            AXUIElementSetAttributeValue(window, kAXPositionAttribute as CFString, AXValueCreate(.cgPoint, &at)!)
            AXUIElementSetAttributeValue(window, kAXSizeAttribute as CFString, AXValueCreate(.cgSize, &size)!)
        }
    }
    say(windows(of: words[2]).map { box(area($0)) })
case "plain": // no colours on the desktop but those of the card
    let file = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("plain.png")
    let grey = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 64, pixelsHigh: 64, bitsPerSample: 8, samplesPerPixel: 3, hasAlpha: false,
                                isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    for x in 0..<64 { for y in 0..<64 { grey.setColor(NSColor(deviceRed: 0.3, green: 0.3, blue: 0.3, alpha: 1), atX: x, y: y) } }
    try! grey.representation(using: .png, properties: [:])!.write(to: file)
    say(NSScreen.screens.map { screen -> String in
        do { try NSWorkspace.shared.setDesktopImageURL(file, for: screen, options: [:]) } catch { return "\(error)" }
        return "grey"
    })
default: say("what?")
}
