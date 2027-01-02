// A folding iPhone in each of its poses: the app's pages, and a message being written while the phone is opened, turned and
// closed. All places are in the app's own points.
import UIKit
import XCTest

final class DuoTests: FollowCase {
    var isOpen = false, lit = CGSize.zero
    /// The inner screen is the larger one, and only one of the two shows anything.
    override func photo() -> XCUIScreenshot {
        let all = XCUIScreen.screens.map { $0.screenshot() }
        func area(_ one: XCUIScreenshot) -> CGFloat { one.image.size.width * one.image.size.height }
        let sorted = all.sorted { area($0) < area($1) }, now = (isOpen ? sorted.last : sorted.first) ?? XCUIScreen.main.screenshot()
        lit = now.image.size
        return now
    }
    /// An app that was built with Xcode 26 is drawn on a part of the screen, larger or smaller than it is. Its window's
    /// frame has the screen's points, and only the app's has its own. While the phone is open XCUITest goes on to name
    /// places of the outer screen. The app stands in the middle of the inner one then, as tall as that if it just fits.
    var drawn: CGRect {
        guard isOpen else { return app.windows.firstMatch.exists ? app.windows.firstMatch.frame : app.frame }
        let whole = inner, fits = min(whole.width / size.width, whole.height / size.height), k = fits < 1.01 ? fits : 1
        return CGRect(x: (whole.width - size.width * k) / 2, y: (whole.height - size.height * k) / 2, width: size.width * k, height: size.height * k)
    }
    /// Held upright its content lies on the long side.
    var inner: CGSize { side ? CGSize(width: 668.67, height: 950.67) : CGSize(width: 950.67, height: 668.67) }
    var side = false
    /// On the inner screen the Mac does it (touch.m), by how far across and down the place is as that screen stands upright.
    override func touch(_ x: CGFloat, _ y: CGFloat) {
        guard isOpen else { return super.touch(x, y) }
        let across = (drawn.minX + x * factor) / inner.width, down = (drawn.minY + y * factor) / inner.height
        let at = side ? CGPoint(x: across, y: down) : CGPoint(x: down, y: 1 - across)
        note("    " + asked(String(format: "%.4f %.4f 60", at.x, at.y), "tap", "tapped") + ", for \(Int(x)),\(Int(y))")
    }
    /// What the Mac sees of the inner screen, beside XCUITest's own picture.
    override func shot(_ name: String) {
        super.shot(name)
        if isOpen { _ = asked(out + "/\(name)-mac.png", "shoot", "shot") }
    }
    var factor: CGFloat { drawn.width / app.frame.width }
    override func screen(_ x: CGFloat, _ y: CGFloat) -> XCUICoordinate {
        (app.windows.firstMatch.exists ? app.windows.firstMatch : app).coordinate(withNormalizedOffset: CGVector(dx: x / size.width, dy: y / size.height))
    }
    override func seen(_ size: CGSize) -> CGRect {
        CGRect(x: -drawn.minX / factor, y: -drawn.minY / factor, width: lit.width / factor, height: lit.height / factor)
    }
    override var edge: CGFloat {
        let k = app.keyboards.firstMatch
        return !isOpen && k.exists && k.frame.height > 80 ? (k.frame.minY - drawn.minY) / factor : size.height
    }
    /// The middle of the row at a page's top, as the search field stands.
    override var bar: CGFloat { row }
    var row: CGFloat = 24
    /// Starts the app in a pose that the phone has already.
    func begin(_ what: String, side: Bool = false) {
        start("apple", "system"); typed = false; tell(what); if side { turn(true) }
        if let search = place("Search mail") { row = search.y } else { say(false, "\(what): the search field") }
        note("\(what): the page's first row is at \(Int(row))")
    }

    func tell(_ what: String) {
        let all = XCUIScreen.screens.map { "\($0.screenshot().image.size)" }
        note("\(what): the app is \(app.frame), drawn at \(drawn), \(String(format: "%.3f", factor)) as large, the screens \(all)")
        wide = app.frame.width; high = app.frame.height
    }
    /// Folds or turns a folding iPhone by pose.m, as XCUITest can't do it there: "angle 180" or "turn landscape-left".
    @discardableResult func ask(_ line: String) -> String {
        if line.hasPrefix("turn") { side = line != "turn portrait" }
        return asked(line, "ask", "done")
    }
    func asked(_ line: String, _ by: String, _ done: String) -> String {
        let folder = URL(fileURLWithPath: out).deletingLastPathComponent().appendingPathComponent("pose").path, files = FileManager.default
        try? files.removeItem(atPath: folder + "/" + done)
        try? line.write(toFile: folder + "/" + by, atomically: true, encoding: .utf8)
        for _ in 0..<100 where !files.fileExists(atPath: folder + "/" + done) { Thread.sleep(forTimeInterval: 0.1) }
        return ((try? String(contentsOfFile: folder + "/" + done, encoding: .utf8)) ?? "NO answer to \(line)").trimmingCharacters(in: .newlines)
    }
    /// The first keyboard of a new phone has a page of iOS's own over it, and a hardware key would put the keyboard away.
    override func type(_ text: String) {
        for _ in 0..<4 where !isOpen {
            let tip = app.buttons["Continue"].firstMatch
            guard tip.waitForExistence(timeout: 1.5) else { break }
            note("iOS's page over the keyboard"); tip.tap(); pause(1.5)
        }
        guard isOpen else { typed = true; return super.type(text) }
        // Its keys can't be found there. What is typed isn't what this is about.
        note("nothing is typed on the open phone")
    }
    func fold(_ degrees: Double) { note("    " + ask("angle \(Int(degrees))")); isOpen = degrees > 90; pause(4) }
    override func turn(_ side: Bool) { note("    " + ask(side ? "turn landscape-left" : "turn portrait")); pause(3); tell(side ? "on its side" : "upright") }
    var typed = false
    /// Everything that is written shows, with the row of Send above the keyboard.
    func wrote(_ name: String, _ what: String) {
        let there = keyboard(what); shot(name)
        say(there != nil, "\(what): the keyboard is there")
        if typed { stands("hello", what) }
        stands("Save draft", what)
    }
    /// Started in each pose, as an app on an open one can stay blank.
    func test1Poses() {
        for (n, name, degrees, side) in [("a", "closed", 0.0, false), ("b", "open", 180, false), ("c", "open, on its side", 180, true)] {
            ask("turn portrait"); fold(degrees)
            begin(name, side: side)
            shot(n + "1-list"); first(); shot(n + "2-message"); tap(33, bar, wait: 2); shot(n + "3-list-again")
            new("apple"); shot(n + "4-new"); press("Write your message", scrolls: 0); type("hello"); wrote(n + "5-typed", name)
            begin(name, side: side)
            tap(33, bar, wait: 2); shot(n + "6-folders"); press("Settings", -1, scrolls: 0, wait: 2.5); shot(n + "7-settings")
            tap(33, bar, wait: 2); press("Accounts", scrolls: 0, wait: 2.5); shot(n + "8-accounts")
        }
    }
    /// Folded, turned and unfolded with a message being written. The page follows, and nothing of it is lost.
    func test2Folds() {
        ask("turn portrait"); fold(0)
        begin("closed")
        new("apple"); press("Write your message", scrolls: 0); type("hello"); wrote("d1-closed", "closed")
        fold(180); tell("opened"); wrote("d2-open", "opened")
        turn(true); wrote("d3-side", "on its side")
        fold(110); tell("half open"); wrote("d4-half", "half open")
        fold(180); turn(false); wrote("d5-upright", "upright again")
        fold(0); tell("closed again"); wrote("d6-closed", "closed again")
    }
}
