// The system's print window over an open message, with real touches.
import UIKit
import XCTest

class PrintCase: FollowCase {
    var shown: XCUIApplication { app }
    /// The words of UIKit's own parts. The app draws its own, so they aren't among them.
    func words(_ of: XCUIApplication) -> [String] { things(of).filter { !$0.label.isEmpty }.map { "\($0.type.rawValue):\($0.label) \(Int($0.frame.minX)),\(Int($0.frame.minY)) \(Int($0.frame.width))x\(Int($0.frame.height))" } }
    func tree(_ name: String, _ of: XCUIApplication) { try? of.debugDescription.write(toFile: out + "/\(name).txt", atomically: true, encoding: .utf8) }
    func isOpen(_ of: XCUIApplication) -> Bool { things(of).contains { $0.label.lowercased() != "print message" && ($0.label.hasPrefix("Print") && $0.type != .application || $0.label == "Cancel" || $0.label == "Printer" || $0.label.contains("Options")) } }
    /// Waits for the print window, and says after how many seconds it came.
    @discardableResult func opens(_ name: String, within time: TimeInterval = 60, of other: XCUIApplication? = nil) -> Bool {
        let of = other ?? app, begun = Date()
        while Date().timeIntervalSince(begun) < time {
            if isOpen(of) {
                note("\(name): the window came after \(String(format: "%.1f", Date().timeIntervalSince(begun))) s"); pause(4)
                shot(name); tree(name, of); note("\(name): \(words(of))"); return true
            }
            pause(0.3)
        }
        shot(name + "-none"); tree(name + "-none", of); return false
    }
    func stays(shut name: String, for time: TimeInterval) -> Bool {
        let begun = Date()
        while Date().timeIntervalSince(begun) < time { if isOpen(app) { shot(name + "-came"); return false }; pause(0.5) }
        shot(name); return true
    }
    @discardableResult func cancels(_ name: String) -> Bool {
        let found = things(app).filter { ["Cancel", "Close", "close", "Done", "xmark"].contains($0.label) && $0.frame.width > 10 }
        if let one = found.first { on(one.middle).tap() } else {
            let size = self.size
            note("\(name): no button to close it")
            on(CGPoint(x: 20, y: size.height - 20)).tap()
        }
        pause(2.5); let gone = !isOpen(app); shot(name); say(gone, "\(name): the window is closed"); return gone
    }
    func on(_ p: CGPoint) -> XCUICoordinate { app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: p.x, dy: p.y)) }
    /// Whether an entry is anywhere in the open menu.
    func has(_ look: String, _ title: String) -> Bool {
        for turn in 0..<4 {
            if look == "apple" { if entry(title).exists { return true } } else if place(title) != nil { return true }
            if turn == 3 { return false }
            if look == "apple" { app.collectionViews.firstMatch.swipeUp(velocity: .slow); pause(1) } else { scroll(200) }
        }
        return false
    }
}

final class PhonePrintTests: PrintCase {
    func open(_ subject: String) { press(subject, scrolls: 1, wait: 5) }
    func back() { tap(33, bar, wait: 0) }
    func test1Menus() {
        for look in ["flectar", "apple"] {
            start(look, "print"); shot("a-\(look)-list"); open("Harbour"); shot("a-\(look)-message")
            tap(look == "apple" ? -30 : -32, bar, wait: 2); shot("a-\(look)-menu")
            say(has(look, "Print message"), "\(look): a message's menu has Print message"); shot("a-\(look)-menu-end")
            start(look, "print"); tap(33, bar, wait: 2); shot("a-\(look)-folders"); press("Drafts", scrolls: 0, wait: 3); open("Unfinished"); shot("a-\(look)-draft")
            tap(look == "apple" ? -30 : -32, bar, wait: 2); shot("a-\(look)-draft-menu")
            say(has(look, "Show message source"), "\(look): the draft's menu is open")
            say(!has(look, "Print message"), "\(look): a draft's menu has no Print message"); shot("a-\(look)-draft-menu-end")
        }
    }
    func test2Short() {
        for look in ["apple", "flectar"] {
            start(look, "print"); open("Harbour")
            for turn in 1...2 {
                more(look, "Print message"); say(opens("b-\(look)-\(turn)"), "\(look): print \(turn) opens the window"); cancels("b-\(look)-\(turn)-closed")
            }
        }
        start("apple", "print", dark: true); open("Offers"); more("apple", "Print message"); say(opens("b-dark"), "with the phone dark"); cancels("b-dark-closed"); phone(dark: false)
    }
    func test3Left() {
        start("apple", "print"); open("Report"); pause(4); shot("c-report")
        more("apple", "Print message"); say(opens("c-long", within: 120), "the long message opens the window"); cancels("c-long-closed")
        let asked = Date(); quick("Print message"); back()
        note("back \(String(format: "%.1f", Date().timeIntervalSince(asked))) s after the menu"); pause(1); shot("c-left")
        say(stays(shut: "c-left-later", for: 60), "no window comes after the message is left")
        open("Harbour"); more("apple", "Print message"); say(opens("c-after"), "the next print opens the window"); cancels("c-after-closed")
    }
    /// The menu's entry, without a pause after it.
    func quick(_ title: String) { tap(-30, bar, wait: 0.4); let e = entry(title); _ = e.waitForExistence(timeout: 3); for _ in 0..<3 where !e.isHittable { app.collectionViews.firstMatch.swipeUp(velocity: .slow) }; e.tap() }
    func test4Twice() {
        start("apple", "print"); open("Report"); pause(4)
        quick("Print message"); quick("Print message")
        say(opens("d-twice", within: 120), "two presses open the window"); pause(15)
        say(isOpen(app), "it is still open 15 s later"); shot("d-twice-later"); cancels("d-twice-closed")
        say(stays(shut: "d-twice-over", for: 45), "and no second one comes")
    }
    func test5Paper() {
        for region in ["es_ES", "en_US"] {
            app.launchArguments = ["-AppleLocale", region]
            start("apple", "print"); open("Harbour"); more("apple", "Print message"); say(opens("e-\(region)"), "\(region) opens the window"); cancels("e-\(region)-closed")
        }
        app.launchArguments = []
    }
}

/// PrintMessage.m alone, asked again 0.3 s after the first time, and as it was before.
final class AgainTests: PrintCase {
    func test1Again() {
        for name in ["Before", "Now"] {
            for later in ["0.1", "0.3", "0.8", "2"] {
                let small = XCUIApplication(bundleIdentifier: "test.window.\(name)")
                small.launchEnvironment = ["LATER": later]; small.launch(); pause(11)
                let open = isOpen(small); shot("f-\(name)-\(later)"); tree("f-\(name)-\(later)", small); note("\(name), again after \(later) s: open \(open), \(words(small))")
                if name == "Now" { say(open, "pressed again after \(later) s the window stays") }
                small.terminate()
            }
        }
    }
}

final class PadPrintTests: PrintCase {
    func test1Pad() {
        start("flectar", "print"); shot("p-list"); press("Harbour", scrolls: 0, wait: 5); shot("p-message")
        for side in [false, true] {
            let held = side ? "side" : "upright"; turn(side); shot("p-\(held)")
            let size = self.size
            on(CGPoint(x: size.width - 32, y: 108)).tap(); pause(2); shot("p-\(held)-menu")
            press("Print message", scrolls: 1, wait: 0.5)
            say(opens("p-\(held)-window"), "\(held): the window opens")
            for one in things(app) where one.type == .other && one.frame.width > 250 && one.frame.width < size.width * 0.8 && one.frame.height > 250 { note("\(held): a part at \(one.frame) of \(size)") }
            turn(!side); shot("p-\(held)-turned"); turn(side); shot("p-\(held)-back"); cancels("p-\(held)-closed")
        }
        turn(false)
    }
}
