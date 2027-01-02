// Throwaway: gives the main screen the mode of this size again.
import CoreGraphics

let size = CommandLine.arguments.dropFirst().compactMap { Int($0) }
let main = CGMainDisplayID()
let modes = CGDisplayCopyAllDisplayModes(main, nil) as? [CGDisplayMode] ?? []
if let mode = modes.first(where: { $0.width == size[0] && $0.height == size[1] }) {
    var config: CGDisplayConfigRef?
    CGBeginDisplayConfiguration(&config)
    CGConfigureDisplayWithDisplayMode(config, main, mode, nil)
    let done = CGCompleteDisplayConfiguration(config, .forSession)
    print("the main screen is \(size[0]) x \(size[1]) again: \(done == .success)")
} else {
    print("no such mode among \(modes.map { "\($0.width)x\($0.height)" })")
}
