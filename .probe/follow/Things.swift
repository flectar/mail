// What the Settings app shows, for Keyboards.swift.
import UIKit
import XCTest

/// One element of the screen, from a single look at all of it.
struct Thing {
    let type: XCUIElement.ElementType, label: String, id: String, frame: CGRect, within: String, selected: Bool
    var middle: CGPoint { CGPoint(x: frame.midX, y: frame.midY) }
}
func things(_ app: XCUIApplication) -> [Thing] {
    guard let top = try? app.snapshot() else { return [] }
    var found: [Thing] = []
    func go(_ one: any XCUIElementSnapshot, _ within: String) {
        found.append(Thing(type: one.elementType, label: one.label, id: one.identifier, frame: one.frame, within: within, selected: one.isSelected))
        for child in one.children { go(child, within) }
    }
    go(top, "")
    return found
}
func append(_ s: String, to out: String) {
    let line = s + "\n", path = out + "/log.txt"
    if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() } else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
}
func tap(_ p: CGPoint) {
    let settings = XCUIApplication(bundleIdentifier: "com.apple.Preferences")
    settings.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: p.x, dy: p.y)).tap()
}
