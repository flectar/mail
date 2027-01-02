// Stand-ins for the parts of Apple's interface tests that the tests here use, so that Linux can check their types.
import Foundation
import UIKit
import XCTest

protocol XCUIElementSnapshot {
    var elementType: XCUIElement.ElementType { get }
    var label: String { get }
    var identifier: String { get }
    var frame: CGRect { get }
    var isSelected: Bool { get }
    var children: [any XCUIElementSnapshot] { get }
}
class XCUICoordinate {
    func withOffset(_ offset: CGVector) -> XCUICoordinate { self }
    func tap() {}
}
class XCUIElement {
    enum ElementType: UInt { case any, other, application, window, alert, button, key, keyboard, cell, staticText, searchField }
    var exists = true, isEnabled = true, label = "", identifier = "", frame = CGRect.zero
    let windows = XCUIElementQuery(), buttons = XCUIElementQuery(), keyboards = XCUIElementQuery(), menuItems = XCUIElementQuery(), alerts = XCUIElementQuery(), navigationBars = XCUIElementQuery(), textFields = XCUIElementQuery(), searchFields = XCUIElementQuery(), keys = XCUIElementQuery(), collectionViews = XCUIElementQuery()
    var placeholderValue: String? { nil }
    var firstMatch: XCUIElement { self }
    func tap() {}
    func coordinate(withNormalizedOffset: CGVector) -> XCUICoordinate { fatalError() }
    func swipeUp(velocity: CGFloat) {}
    func pinch(withScale: CGFloat, velocity: CGFloat) {}
    func waitForExistence(timeout: TimeInterval) -> Bool { true }
    func snapshot() throws -> any XCUIElementSnapshot { fatalError() }
}
class XCUIElementQuery {
    subscript(_ name: String) -> XCUIElement { fatalError() }
    var firstMatch: XCUIElement { fatalError() }
    var buttons: XCUIElementQuery { fatalError() }
    var cells: XCUIElementQuery { fatalError() }
    func element(boundBy: Int) -> XCUIElement { fatalError() }
    var allElementsBoundByIndex: [XCUIElement] { fatalError() }
}
class XCUIApplication: XCUIElement {
    enum State: UInt { case unknown, runningForeground }
    override init() {}
    init(bundleIdentifier: String) {}
    func launch() {}
    func terminate() {}
    func activate() {}
    var launchEnvironment: [String: String] = [:], state = State.unknown, debugDescription = ""
}
class CGImage {}
class CGColorSpace {}
func CGColorSpaceCreateDeviceGray() -> CGColorSpace { CGColorSpace() }
enum CGImageAlphaInfo: UInt32 { case none }
class CGContext {
    init?(data: UnsafeMutableRawPointer?, width: Int, height: Int, bitsPerComponent: Int, bytesPerRow: Int, space: CGColorSpace, bitmapInfo: UInt32) { nil }
    func draw(_ image: CGImage, in rect: CGRect) {}
}
class UIImage { var size = CGSize.zero, cgImage: CGImage? }
class XCUIScreenshot { var pngRepresentation = Data(), image = UIImage() }
class XCUIScreen {
    static var main: XCUIScreen { fatalError() }
    static var screens: [XCUIScreen] { fatalError() }
    func screenshot() -> XCUIScreenshot { fatalError() }
}
func fingers(_ steps: [[Any]], _ error: inout NSError?) -> Bool { true }
class XCUIDevice {
    enum Button { case home }
    static var shared: XCUIDevice { fatalError() }
    func press(_ button: Button) {}
    var orientation = UIDeviceOrientation.portrait
}
