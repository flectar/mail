// The pages with a field on an iPhone, upright and held sideways, with real touches. Words are found by reading the
// screen, which follow.sh does on the Mac.
import UIKit
import XCTest

class FollowCase: RealCase {
    var size: CGSize { app.frame.size }
    /// The middle of the buttons at a page's top, which starts below the status bar.
    var bar: CGFloat { (high < 700 ? 20 : 60) + 24 }
    /// Where the keyboard starts, or the screen's end.
    var edge: CGFloat {
        let k = app.keyboards.firstMatch
        return k.exists && k.frame.height > 80 ? k.frame.minY : size.height
    }
    /// The screen as it's held, for the Mac to read, or a picture that the Mac took itself.
    func place(_ text: String, _ nth: Int = 1, in picture: String = "") -> CGPoint? {
        let files = FileManager.default, size = self.size
        let scale: CGFloat = picture == "" ? 2 : UIScreen.main.scale
        try? files.removeItem(atPath: out + "/found")
        if picture == "" {
            let form = UIGraphicsImageRendererFormat()
            form.scale = scale
            let image = XCUIScreen.main.screenshot().image
            let upright = UIGraphicsImageRenderer(size: size, format: form).pngData { _ in image.draw(in: CGRect(origin: .zero, size: size)) }
            try? upright.write(to: URL(fileURLWithPath: out + "/finding.png"))
        }
        try? "\(text)\n\(nth)\n\(picture == "" ? "finding" : picture)\n".write(toFile: out + "/find", atomically: true, encoding: .utf8)
        for _ in 0..<80 where !files.fileExists(atPath: out + "/found") { pause(0.25) }
        guard let said = try? String(contentsOfFile: out + "/found", encoding: .utf8) else { note("no answer about \"\(text)\""); return nil }
        let n = said.split(whereSeparator: { $0 == " " || $0 == "\n" }).compactMap { Double($0) }
        return n.count == 2 ? CGPoint(x: n[0] / scale, y: n[1] / scale) : nil
    }
    /// A picture that the Mac takes in so many seconds, while a finger is still on the screen.
    func snap(_ name: String, after: Double) { try? "\(after)\n".write(toFile: out + "/snap-\(name)", atomically: true, encoding: .utf8) }
    /// An entry of UIKit's own menu, which has Apple's capital letters.
    func entry(_ title: String) -> XCUIElement { app.buttons.matching(NSPredicate(format: "label ==[c] %@", title)).firstMatch }
    /// Moves what is in the middle of the page up by so many points, or down below 0. No flick follows.
    func scroll(_ by: CGFloat, rest: TimeInterval = 0.05) {
        let middle = edge / 2, way = max(-edge * 0.6, min(edge * 0.6, by))
        screen(size.width / 2, middle + way / 2).press(forDuration: rest, thenDragTo: screen(size.width / 2, middle - way / 2), withVelocity: .slow, thenHoldForDuration: 0.3)
        pause(0.8)
    }
    /// Taps a word, and looks further down for it where the screen doesn't show it.
    @discardableResult func press(_ text: String, _ nth: Int = 1, scrolls: Int = 5, below: CGFloat = 0, wait: TimeInterval = 1.6) -> Bool {
        for turn in 0...scrolls {
            if let p = place(text, nth), p.y + below < edge { screen(p.x, p.y + below).tap(); pause(wait); return true }
            if turn < scrolls { scroll(160) }
        }
        say(false, "\"\(text)\" to tap"); shot("missing-\(text.prefix(8))"); return false
    }
    /// Taps the word that is nearest to another one, which may be further down.
    @discardableResult func press(_ text: String, by other: String, wait: TimeInterval = 2.5) -> Bool {
        for _ in 0..<9 {
            if let anchor = place(other) {
                let near = (1...4).compactMap { place(text, $0) }.min { abs($0.y - anchor.y) < abs($1.y - anchor.y) }
                if let p = near, abs(p.y - anchor.y) < 90, p.y < edge { screen(p.x, p.y).tap(); pause(wait); return true }
            }
            scroll(200)
        }
        say(false, "\"\(text)\" by \"\(other)\""); shot("missing-\(text.prefix(8))"); return false
    }
    /// Whether a word shows above the keyboard.
    func stands(_ text: String, _ what: String, _ nth: Int = 1) {
        let p = place(text, nth), end = edge
        say(p != nil && p!.y < end, "\(what): \"\(text)\" at \(p.map { "\(Int($0.x)),\(Int($0.y))" } ?? "nowhere"), the keyboard from \(Int(end)) of \(Int(size.height))")
    }
    func closed(_ what: String) { say(keyboard(what) == nil, "\(what): no keyboard") }
    func turn(_ side: Bool) { XCUIDevice.shared.orientation = side ? .landscapeLeft : .portrait; pause(3) }
    /// Whether two words are on one line, or the second is below the first.
    func line(_ first: String, _ second: String, same: Bool, _ what: String) {
        let a = place(first), b = place(second)
        let far = a != nil && b != nil ? b!.y - a!.y : -1000
        say(same ? abs(far) < 14 : far > 14, "\(what): \"\(second)\" is \(Int(far)) below \"\(first)\"")
    }
    /// The first message of the list.
    func first() { tap(200, bar + 66, wait: 2.5) }
    func new(_ look: String) { if look == "apple" { tap(-43, -49, wait: 2.5) } else { tap(-42, -156, wait: 2.5) } }
    /// The menu of an open message.
    func more(_ look: String, _ entry: String) {
        guard look == "apple" else { tap(-32, bar); press(entry, scrolls: 2); return }
        tap(-30, bar)
        // UIKit's menu scrolls where it is longer than the screen.
        let found = self.entry(entry)
        _ = found.waitForExistence(timeout: 2)
        for _ in 0..<3 where !(found.exists && found.isHittable) { app.collectionViews.firstMatch.swipeUp(velocity: .slow); pause(1) }
        guard found.exists else { say(false, "an entry \"\(entry)\""); shot("missing-\(entry.prefix(8))"); return }
        found.tap(); pause(2)
    }
    /// Settings opens on its first section. The button before its title lists them all.
    func settings(_ section: String) {
        tap(33, bar); press("Settings", -1, scrolls: 0, wait: 2.5); shot("settings")
        tap(33, bar, wait: 2); press(section, scrolls: 0, wait: 2.5)
    }
}
