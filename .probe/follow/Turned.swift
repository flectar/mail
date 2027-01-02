// An iPhone that is turned while a keyboard is on the screen. The keyboard has to turn along, as it does for Safari.
import UIKit
import XCTest

final class TurnTests: FollowCase {
    /// Where the keyboard is in an app, with a picture, and whether it lies along the lower end of what the app fills.
    func look(_ name: String, in other: XCUIApplication? = nil) {
        let one = other ?? app, size = one.frame.size, k = one.keyboards.firstMatch
        shot(name)
        let there = k.exists
        let good = there && abs(k.frame.width - size.width) < 3 && abs(k.frame.maxY - size.height) < 3 && k.frame.height > 120
        say(good, "\(name): the keyboard \(there ? "\(k.frame)" : "isn't there"), the app \(Int(size.width)) x \(Int(size.height))")
    }
    func turned(_ name: String, side: Bool, in other: XCUIApplication? = nil) {
        XCUIDevice.shared.orientation = side ? .landscapeLeft : .portrait
        pause(1); shot(name + "-1s"); pause(3); look(name, in: other)
    }
    /// Turned with the keyboard there, and turned back.
    func test1Along() {
        start("apple", "system")
        new("apple"); tap(200, 184, wait: 2.5); keyboard("upright"); look("a1-upright")
        turned("a2-side", side: true)
        type("to"); shot("a3-side-typed")
        turned("a4-upright-again", side: false)
        type("re"); shot("a5-upright-typed")
        turned("a6-side-again", side: true)
    }
    /// The keyboard comes on a phone that is held sideways already.
    func test2Side() {
        start("apple", "system")
        new("apple"); turned("b1-side-without", side: true)
        let size = app.frame.size
        screen(size.width / 2, 120).tap(); pause(2.5); keyboard("sideways"); look("b2-side")
        turned("b3-upright", side: false)
        turned("b4-side-again", side: true)
    }
    /// Another look, and after the app was away.
    func test3Away() {
        start("flectar", "system")
        new("flectar"); tap(200, 184, wait: 2.5); keyboard("upright"); look("c1-upright")
        XCUIDevice.shared.press(.home); pause(2); app.activate(); pause(3); look("c2-back")
        turned("c3-side", side: true)
        turned("c4-upright", side: false)
    }
    /// Apple's own app on the same system.
    func test4Safari() {
        let safari = XCUIApplication(bundleIdentifier: "com.apple.mobilesafari")
        XCUIDevice.shared.orientation = .portrait
        safari.launch(); pause(4); shot("d0-safari")
        for word in ["Continue", "Not Now", "Skip"] where safari.buttons[word].exists { safari.buttons[word].tap(); pause(1.5) }
        for name in ["TabBarItemTitle", "Address", "URL"] {
            let field = safari.descendants(matching: .any)[name].firstMatch
            if field.exists { field.tap(); pause(2.5); break }
        }
        look("d1-upright", in: safari)
        turned("d2-side", side: true, in: safari)
        turned("d3-upright-again", side: false, in: safari)
    }
}
