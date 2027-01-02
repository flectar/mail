// The way back to the top of a page, by its tab and by the phone's status bar.
import UIKit
import XCTest

/// A page goes back to its top from its tab and from the phone's own status bar.
class TopCase: FollowCase {
    let look = "apple"
    /// A tap where the clock stands, beside the camera, as the system hears it.
    func clock(_ what: String) {
        let bar = XCUIApplication(bundleIdentifier: "com.apple.springboard").statusBars.firstMatch
        if bar.exists && bar.frame.height > 0 {
            note("\(what): the status bar is at \(bar.frame)")
            bar.coordinate(withNormalizedOffset: CGVector(dx: 0.12, dy: 0.5)).tap()
        } else {
            note("\(what): no status bar to be seen, the place is tapped")
            screen(size.width * 0.12, high < 700 ? 10 : 34).tap()
        }
        pause(2.2)
    }
    /// Scrolls away from the page as it is now, and says whether it is so again after a tap.
    func returns(_ what: String, _ name: String, by way: CGFloat = 0, least: Double = 0.03, _ asked: () -> Void) {
        let top = see(name + "-0"), step = way == 0 ? edge * 0.5 : way
        scroll(step); scroll(step)
        other(top, see(name + "-1-away"), "\(what) scrolls", by: least)
        asked()
        same(top, see(name + "-2-back"), "\(what) is back at its top")
    }
}

final class TopTests: TopCase {
    func test1Lists() {
        start(look, "system")
        returns("the mail list", "a1") { self.clock("mail") }
        // The tabs hide while the list is scrolled down, and come back as it goes up a little.
        returns("the mail list", "a2") { self.scroll(-70); self.shot("a2-tabs"); self.tap(50, -50, wait: 2.2) }
        tap(127, -50, wait: 1.8); shot("a3-calendar"); press("Month", scrolls: 0); shot("a3-month")
    }
    func test2Message() {
        start(look, "system"); first()
        returns("an open message", "b1") { self.clock("message") }
        tap(33, bar, wait: 2); shot("b2-list")
    }
    func test3Settings() {
        start(look, "system"); settings("Accounts"); tap(33, bar, wait: 2); press("General", scrolls: 0, wait: 2.5)
        returns("Settings", "c1") { self.clock("settings") }
    }
    /// The composer has the keyboard open, and its text goes to its start.
    func test4Composer() {
        start(look, "system"); first(); more(look, "Edit as new"); shot("d1-opened")
        for _ in 0..<20 where place("Roadmap contract") == nil { text(-300) }
        returns("a draft", "d2", least: 0.015) { self.clock("draft") }
    }
    /// Nothing under a question moves.
    func test5Menu() {
        start(look, "system"); scroll(300); scroll(300); scroll(-70); let away = see("e1-away")
        tap(33, bar, wait: 1.8); shot("e2-drawer"); clock("drawer"); shot("e3-drawer-after"); tap(-24, 460, wait: 1.8)
        same(away, see("e4-closed"), "the list under the drawer stayed")
    }
}

/// The wide layout has the folders, the list from 240 and the open message from 630 on, side by side.
class PadCase: TopCase {
    let list: CGFloat = 435, message: CGFloat = 820
    /// The part of a picture between two places across the screen.
    func part(_ image: UIImage, _ from: CGFloat, _ to: CGFloat) -> UIImage {
        let size = self.size, form = UIGraphicsImageRendererFormat()
        form.scale = 1
        return UIGraphicsImageRenderer(size: CGSize(width: to - from, height: size.height), format: form).image { _ in
            image.draw(in: CGRect(x: -from, y: 0, width: size.width, height: size.height))
        }
    }
    func lists(_ image: UIImage) -> UIImage { part(image, 244, 626) }
    func messages(_ image: UIImage) -> UIImage { part(image, 640, size.width) }
    /// Moves what is below a place up by so many points.
    func drag(_ x: CGFloat, _ by: CGFloat) {
        let middle = size.height / 2
        screen(x, middle + by / 2).press(forDuration: 0.05, thenDragTo: screen(x, middle - by / 2), withVelocity: .slow, thenHoldForDuration: 0.3)
        pause(0.8)
    }
}

final class PadTopTests: PadCase {
    /// A tap on the status bar, that far across the screen.
    func above(_ x: CGFloat) {
        let bar = XCUIApplication(bundleIdentifier: "com.apple.springboard").statusBars.firstMatch
        if bar.exists && bar.frame.height > 0 {
            note("the status bar is at \(bar.frame), tapped at \(Int(x))")
            bar.coordinate(withNormalizedOffset: CGVector(dx: x / size.width, dy: 0.5)).tap()
        } else {
            note("no status bar to be seen, tapped at \(Int(x))"); screen(x, 12).tap()
        }
        pause(2.2)
    }
    func sides(_ name: String, _ held: String) {
        let top = see(name + "0")
        drag(list, 400); drag(message, 400)
        let away = see(name + "1-away")
        other(lists(top), lists(away), "\(held): the list scrolls")
        other(messages(top), messages(away), "\(held): the message scrolls")
        above(message)
        let first = see(name + "2-above-the-message")
        same(messages(top), messages(first), "\(held): the message is back at its top")
        same(lists(away), lists(first), "\(held): and the list stayed")
        above(list)
        let second = see(name + "3-above-the-list")
        same(lists(top), lists(second), "\(held): then the list is back at its top")
        same(messages(top), messages(second), "\(held): and the message stayed")
    }
    func test1SideBySide() {
        start(look, "long"); shot("p0")
        tap(list, 240, wait: 3); sides("p1-", "upright")
        turn(true); sides("p2-", "sideways"); turn(false)
    }
    /// The folders may all fit, so what they do is only told.
    func test2Folders() {
        start(look, "system"); drag(120, 300); let away = see("q0-folders")
        above(120); note("the folders moved by \(String(format: "%.4f", apart(part(away, 0, 236), part(see("q1-folders"), 0, 236))))")
    }
}
