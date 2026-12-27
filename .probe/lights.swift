import AppKit
import ApplicationServices
// lights PID: where the first window's own three buttons are, in points from the screen's top left.
let app = AXUIElementCreateApplication(pid_t(CommandLine.arguments[1])!)
func attribute(_ e: AXUIElement, _ n: String) -> AnyObject? {
    var v: AnyObject?
    return AXUIElementCopyAttributeValue(e, n as CFString, &v) == .success ? v : nil
}
for window in (attribute(app, kAXWindowsAttribute) as? [AXUIElement]) ?? [] {
    for name in [kAXCloseButtonAttribute, kAXMinimizeButtonAttribute, kAXFullScreenButtonAttribute, kAXZoomButtonAttribute] as [String] {
        guard let found = attribute(window, name) else { continue }
        let button = found as! AXUIElement
        var p = CGPoint.zero, s = CGSize.zero
        if let v = attribute(button, kAXPositionAttribute) { AXValueGetValue(v as! AXValue, .cgPoint, &p) }
        if let v = attribute(button, kAXSizeAttribute) { AXValueGetValue(v as! AXValue, .cgSize, &s) }
        print(name, p.x, p.y, s.width, s.height)
    }
    print("end", (attribute(window, kAXTitleAttribute) as? String) ?? "")
}
