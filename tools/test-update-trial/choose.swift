import AppKit
import ApplicationServices

let environment = ProcessInfo.processInfo.environment
guard environment["GITHUB_ACTIONS"] == "true", environment["RUNNER_ENVIRONMENT"] == "github-hosted",
      environment["GITHUB_REPOSITORY"] == "musterkill007/meldow",
      CommandLine.arguments.count == 2, ["download", "install"].contains(CommandLine.arguments[1]) else {
    exit(2)
}
// Never request a permission or change the runner's privacy settings.
guard AXIsProcessTrusted() else { exit(3) }
let title = CommandLine.arguments[1] == "download" ? "Download update" : "Restart to update"

func attribute(_ node: AXUIElement, _ key: String) -> CFTypeRef? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(node, key as CFString, &value) == .success else { return nil }
    return value
}

func press(_ node: AXUIElement, depth: Int = 0) -> Bool {
    guard depth < 35 else { return false }
    if attribute(node, kAXRoleAttribute) as? String == kAXButtonRole,
       [kAXTitleAttribute, kAXDescriptionAttribute].contains(where: { attribute(node, $0) as? String == title }),
       AXUIElementPerformAction(node, kAXPressAction as CFString) == .success {
        return true
    }
    let children = attribute(node, kAXChildrenAttribute) as? [AXUIElement] ?? []
    return children.contains { press($0, depth: depth + 1) }
}

for _ in 0..<10 {
    for app in NSWorkspace.shared.runningApplications where app.bundleIdentifier == "app.meldow.test.ui" {
        if press(AXUIElementCreateApplication(app.processIdentifier)) { exit(0) }
    }
    Thread.sleep(forTimeInterval: 0.5)
}
exit(3)
