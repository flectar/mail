// A window of an iPad that doesn't fill the screen, with the keyboard over a part of it. follow.sh runs it last, as iPadOS
// keeps the window as it was for the next start.
import UIKit
import XCTest

final class PadWindowTests: FollowCase {
    let home = XCUIApplication(bundleIdentifier: "com.apple.springboard")
    /// Where the window is on the screen.
    var window: CGRect { app.windows.firstMatch.exists ? app.windows.firstMatch.frame : app.frame }
    /// Places on the screen and places in the window.
    func on(_ p: CGPoint) -> XCUICoordinate { home.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: p.x, dy: p.y)) }
    override func screen(_ x: CGFloat, _ y: CGFloat) -> XCUICoordinate { let w = window; return on(CGPoint(x: w.minX + x, y: w.minY + y)) }
    override func seen(_ size: CGSize) -> CGRect { let w = window; return CGRect(origin: CGPoint(x: -w.minX, y: -w.minY), size: XCUIScreen.main.screenshot().image.size) }
    /// What the keyboard covers isn't seen in the picture that is read.
    override var edge: CGFloat { size.height }

    func drag(_ from: CGPoint, to end: CGPoint) {
        on(from).press(forDuration: 0.4, thenDragTo: on(end), withVelocity: .slow, thenHoldForDuration: 0.3); pause(3)
    }
    /// By its top, to where its upper left corner shall be.
    func move(to corner: CGPoint) {
        let w = window, grip = CGPoint(x: w.midX, y: w.minY + 14)
        drag(grip, to: CGPoint(x: grip.x + corner.x - w.minX, y: grip.y + corner.y - w.minY))
        note("the window went from \(w) to \(window), and the keyboard is at \(app.keyboards.firstMatch.exists ? "\(app.keyboards.firstMatch.frame)" : "nowhere")")
    }
    /// How far down the screen the row with Send is.
    func row(_ what: String) -> CGFloat? {
        guard let p = place("Save draft") else { say(false, "\(what): the row with Send"); return nil }
        let w = window
        note("\(what): the row with Send is at \(Int(w.minY + p.y)) of the screen, the window ends at \(Int(w.maxY))")
        return w.minY + p.y
    }
    func ends(_ what: String) {
        guard let now = row(what) else { return }
        say(window.maxY - now < 80, "\(what): the row stands at the window's end, \(Int(window.maxY - now)) above it")
    }
    /// The choice is a page of Settings.
    func letAppsHaveWindows() {
        let settings = XCUIApplication(bundleIdentifier: "com.apple.Preferences")
        settings.activate(); pause(5)
        for name in ["Multitasking & Gestures", "Windowed Apps"] {
            var found: Thing?
            for turn in 0..<6 {
                found = things(settings).first { $0.label == name && $0.frame.height > 10 && $0.frame.minY > 70 && $0.frame.maxY < 1340 }
                if found != nil || turn == 5 { break }
                drag(CGPoint(x: 160, y: 1100), to: CGPoint(x: 160, y: 500))
            }
            guard let found else { say(false, "\"\(name)\" in Settings"); shot("w0-missing"); continue }
            on(found.middle).tap(); pause(2.5)
        }
        let asked = settings.alerts.firstMatch
        if asked.exists { note("the system asked: \(asked.label)"); asked.buttons.element(boundBy: 1).tap(); pause(1.5) }
        shot("w0-settings"); XCUIDevice.shared.press(.home); pause(2)
    }
    /// The row with Send stands on the keyboard wherever the window is moved to, and at the window's end once the keyboard
    /// doesn't reach that.
    func test1Moved() {
        let whole = XCUIScreen.main.screenshot().image.size
        letAppsHaveWindows(); start("apple", "system")
        if window.width >= whole.width { drag(CGPoint(x: whole.width - 7, y: whole.height - 7), to: CGPoint(x: 720, y: 1040)) }
        note("the window is at \(window), the app says \(app.frame)"); shot("w1-small")
        guard window.width < 600 else { return say(false, "the window gets smaller") }
        wide = window.width; high = window.height
        move(to: CGPoint(x: 300, y: 300)); new("apple"); shot("w2-new")
        guard let first = row("a new message") else { return }
        for (n, corner) in [CGPoint(x: 535, y: 474), CGPoint(x: 100, y: 40), CGPoint(x: 400, y: 420)].enumerated() {
            move(to: corner); shot("w\(3 + n)-moved")
            if n == 1 { ends("above the keyboard") } else if let now = row("moved") {
                say(abs(now - first) < 8, "the row stays on the keyboard, \(Int(now - first)) off")
            }
        }
        press("Write your message"); type("hello"); shot("w6-typed"); stands("hello", "what is typed shows")
        let away = app.buttons["Hide keyboard"].firstMatch
        guard away.waitForExistence(timeout: 3) else { return say(false, "the key that hides the keyboard") }
        away.tap(); pause(2.5); shot("w7-away"); ends("after the keyboard's own key")
    }
}
