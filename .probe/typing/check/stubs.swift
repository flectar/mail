// Stand-ins for the parts of Apple's interface tests that the tests here use, so that Linux can check their types.
import Foundation
import XCTest

protocol XCUIElementSnapshot {
    var elementType: XCUIElement.ElementType { get }
    var label: String { get }
    var identifier: String { get }
    var frame: CGRect { get }
    var isSelected: Bool { get }
    var children: [any XCUIElementSnapshot] { get }
}
class XCUIElement {
    enum ElementType: UInt { case any, other, application, window, alert, button, key, keyboard, cell, staticText }
    var exists = true, isEnabled = true, label = "", identifier = "", frame = CGRect.zero
    let buttons = XCUIElementQuery(), keyboards = XCUIElementQuery(), menuItems = XCUIElementQuery(), alerts = XCUIElementQuery(), navigationBars = XCUIElementQuery()
    var firstMatch: XCUIElement { self }
    func tap() {}
    func swipeUp(velocity: CGFloat) {}
    func waitForExistence(timeout: TimeInterval) -> Bool { true }
    func snapshot() throws -> any XCUIElementSnapshot { fatalError() }
}
class XCUIElementQuery {
    subscript(_ name: String) -> XCUIElement { fatalError() }
    var firstMatch: XCUIElement { fatalError() }
    var buttons: XCUIElementQuery { fatalError() }
    func element(boundBy: Int) -> XCUIElement { fatalError() }
    var allElementsBoundByIndex: [XCUIElement] { fatalError() }
}
class XCUIApplication: XCUIElement {
    enum State: UInt { case unknown, runningForeground }
    override init() {}
    init(bundleIdentifier: String) {}
    func launch() {}
    func terminate() {}
    var launchEnvironment: [String: String] = [:], state = State.unknown, debugDescription = ""
}
class XCUIScreenshot { var pngRepresentation = Data() }
class XCUIScreen {
    static var main: XCUIScreen { fatalError() }
    func screenshot() -> XCUIScreenshot { fatalError() }
}
func fingers(_ steps: [[Any]], _ error: inout NSError?) -> Bool { true }
