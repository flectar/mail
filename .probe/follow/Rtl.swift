// The interface from right to left on an iPhone and an iPad: what UIKit draws of it, the swipe that goes back, and both
// ways of holding a phone on its side.
import UIKit
import XCTest

class RtlCase: FollowCase {
    let look = "apple"
    var turned = false
    /// Places are written for the interface from left to right.
    func side(_ x: CGFloat) -> CGFloat { let at = x < 0 ? wide + x : x; return turned ? wide - at : at }
    override func tap(_ x: CGFloat, _ y: CGFloat, wait: TimeInterval = 1.2) { super.tap(side(x), y, wait: wait) }
    override func beside() { tap(24, high * 0.62, wait: 1.4) }
    /// The folders cover the page from the side the interface starts at.
    func folders(_ name: String) { tap(33, bar, wait: 1.8); shot(name); tap(-12, high * 0.62, wait: 1.4) }
    func begin(_ right: Bool, dark: Bool = false, look: String = "apple") {
        turned = right
        start(look, "system", dark: dark, also: right ? ["FLECTAR_RIGHT_TO_LEFT": "1"] : [:])
        note("-- \(right ? "from right to left" : "from left to right")")
    }
    /// A finger from one of the screen's edges, over a part of its width.
    func swipe(fromTheRight: Bool, over part: CGFloat, hold: TimeInterval = 0) {
        let y = high * 0.5, from: CGFloat = fromTheRight ? wide - 1 : 1
        screen(from, y).press(forDuration: 0.05, thenDragTo: screen(fromTheRight ? wide * (1 - part) : wide * part, y), withVelocity: .default, thenHoldForDuration: hold)
        pause(1.4)
    }
    /// Where a menu's entries are, and on which side their text and picture stand.
    func menu(_ name: String, at x: CGFloat) {
        shot(name)
        let entries = app.collectionViews.firstMatch
        guard entries.waitForExistence(timeout: 2) else { say(false, "\(name): a menu"); return }
        let f = entries.frame, first = entries.buttons.firstMatch
        note("\(name): menu at \(f), first entry \(first.exists ? "\"\(first.label)\" \(first.frame)" : "none")")
        let toTheRight = f.midX > wide / 2
        say(toTheRight == (x > wide / 2), "\(name): the menu is at the side its button is on")
    }
}

final class RtlTests: RtlCase {
    /// The list, the folders, a message, its menu, and going back with a finger.
    func pages(_ right: Bool, _ n: String) {
        begin(right); shot("\(n)1-list")
        folders("\(n)2-folders")
        let list = see("\(n)3-list")
        first(); let message = see("\(n)4-message"); other(list, message, "a message opens")
        tap(-30, bar); menu("\(n)5-menu", at: side(-30)); beside()
        swipe(fromTheRight: !right, over: 0.7)
        same(message, see("\(n)6-other-edge"), "a swipe from the edge where the page ends does nothing")
        swipe(fromTheRight: right, over: 0.12)
        same(message, see("\(n)7-short"), "a short one from where it starts stays on the message")
        swipe(fromTheRight: right, over: 0.7)
        let back = see("\(n)8-back"); other(message, back, "a longer one goes back"); same(list, back, "to the list")
        tap(127, -50, wait: 2); shot("\(n)9-calendar")
        press("Month", scrolls: 0); shot("\(n)10-month")
    }
    func test1Pages() { pages(true, "a") }
    func test2Before() { pages(false, "b") }
    /// A message is swiped in the list, to both sides.
    func test3Swipes() {
        begin(true)
        for (name, from, to) in [("c1-to-the-left", 0.75, 0.25), ("c2-to-the-right", 0.25, 0.75)] {
            snap(name, after: 1.4)
            app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: wide * from, dy: bar + 150))
                .press(forDuration: 0.05, thenDragTo: screen(wide * to, bar + 150), withVelocity: .slow, thenHoldForDuration: 2)
            pause(2); shot(name + "-after")
        }
        hold(wide / 2, bar + 150); menu("c3-held", at: wide)
    }
    /// A question of UIKit's, and the keyboard.
    func test4Composer() {
        begin(true); new(look); shot("d1-new"); type("ana\n"); type("\n"); type("lunch\n"); type("hello"); shot("d2-written"); keyboard("d2")
        turn(true); shot("d3-side"); turn(false)
        tap(33, bar, wait: 2); native("d4-question"); shot("d5-question")
    }
    /// The lists of Settings, and a field with a list.
    func test5Settings() {
        begin(true); settings("General"); shot("e1-general")
        if let row = place("Message appearance") ?? place("Theme") ?? place("Language") {
            screen(wide - row.x, row.y).tap(); pause(1.6); native("e2-list"); beside()
        }
        scroll(300); shot("e3-further"); tap(33, bar, wait: 2); shot("e4-sections"); press("Accounts", scrolls: 0); shot("e5-accounts")
    }
    /// Beside the camera and the bar below, with the phone on either side.
    func test6Sideways() {
        begin(true); first()
        for (name, way) in [("left", UIDeviceOrientation.landscapeLeft), ("right", .landscapeRight)] {
            XCUIDevice.shared.orientation = way; pause(3); shot("f-\(name)")
        }
        XCUIDevice.shared.orientation = .portrait; pause(3)
    }
    func test7Dark() { begin(true, dark: true); shot("g1-dark"); folders("g2-dark-folders"); first(); tap(-30, bar); menu("g3-dark-menu", at: side(-30)) }
    /// The other looks have the swipe and the questions of the app itself.
    func test8Flectar() {
        begin(true, look: "flectar"); shot("h1-list"); first(); let message = see("h2-message")
        swipe(fromTheRight: true, over: 0.7); other(message, see("h3-back"), "a swipe from the right edge goes back in Flectar's own look")
    }
}

/// The wide layout on an iPad, with the folders beside the list.
final class PadRtlTests: RtlCase {
    func pages(_ right: Bool, _ n: String) {
        begin(right); shot("\(n)1"); tap(435, 240, wait: 3); shot("\(n)2-message")
        tap(120, 300, wait: 2); shot("\(n)3-folder")
        turn(true); shot("\(n)4-side"); turn(false)
        // The button that hides the folders, and what is where they were.
        let before = see("\(n)5-folders")
        tap(33, 36, wait: 2); other(before, see("\(n)6-pressed"), "the first button does something"); native("\(n)7-buttons")
    }
    func test1Turned() { pages(true, "p") }
    func test2Before() { pages(false, "q") }
    func test3Menus() {
        begin(true); tap(435, 240, wait: 3); hold(side(435), 330); menu("r1-row", at: wide)
        beside(); tap(-30, 36); native("r2-end")
    }
}
