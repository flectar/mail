// A Chinese word that is still being composed. The app draws a message and an event's description itself, so only
// here it shows whether the cursor goes to where a finger is inside of that word.
import UIKit
import XCTest

final class ComposeTests: FollowCase {
    /// The word and its cursor, which blinks.
    func watch(_ name: String) { for n in 1...4 { shot("\(name)-\(n)"); pause(0.17) } }
    /// Taps the text and goes on to the keyboard for Chinese.
    func chinese(_ i: String, _ y: CGFloat) -> Bool {
        screen(size.width / 2, y).tap(); pause(1.6); keyboard("\(i) before")
        let globe = app.buttons["Next keyboard"].firstMatch
        for _ in 0..<3 where !app.keys["空格"].firstMatch.exists {
            guard globe.waitForExistence(timeout: 3) else { say(false, "\(i): the key for another keyboard"); shot("\(i)-no-globe"); return false }
            globe.tap(); pause(1.5)
        }
        say(app.keys["空格"].firstMatch.exists, "\(i): the Chinese keyboard is there"); shot("\(i)0-keyboard")
        return app.keys["空格"].firstMatch.exists
    }
    /// Types ten letters of a word that isn't finished, and then has a finger in it in several ways.
    func fingers(_ i: String, _ y: CGFloat) {
        guard chinese(i, y) else { return }
        type("nihaonihao"); watch("\(i)1-word")
        // The first syllables of "ni hao ni hao", wherever their line is.
        let word = place("hao") ?? CGPoint(x: 52, y: y)
        note("\(i): the word is at \(word)")
        screen(word.x, word.y).tap(); pause(1); watch("\(i)2-tapped"); say(app.menuItems.firstMatch.exists == false, "\(i): no menu at a tap in the word")
        type("w"); watch("\(i)3-typed")
        film("\(i)4-held") { screen(word.x - 14, word.y).press(forDuration: 2) }
        pause(1); watch("\(i)5-after")
        film("\(i)6-dragged") {
            screen(word.x - 14, word.y).press(forDuration: 0.6, thenDragTo: screen(word.x + 40, word.y), withVelocity: 60, thenHoldForDuration: 1.2)
        }
        pause(1); watch("\(i)7-after")
        app.keys["空格"].firstMatch.tap(); pause(1); shot("\(i)8-chosen")
    }
    func test1Message() {
        start("apple", "system"); new("apple")
        guard let subject = place("Subject") else { say(false, "the composer's rows"); shot("no-composer"); return }
        fingers("q", subject.y + 90)
        // Another field while a word isn't finished keeps its letters.
        type("nihao"); screen(size.width / 2, subject.y).tap(); pause(1.6); shot("q9-left")
    }
    /// A finger at the word takes its cursor along, however it goes, and the text stays where it is. From a few lines
    /// away a finger scrolls the text, and the word goes on.
    func test2Scrolls() {
        start("apple", "system"); first(); more("apple", "Edit as new")
        for _ in 0..<20 where place("You are receiving") == nil { text(400) }
        guard let line = place("Unsubscribe", -1) else { say(false, "the end of the draft"); shot("t-no-line"); return }
        guard chinese("t", line.y) else { return }
        type("nihaonihao"); shot("t1-word")
        guard let word = place("hao") else { say(false, "the word in the draft"); return }
        /// How far down the word is once a finger has gone quickly from one height to another. It can be out of sight.
        func way(_ name: String, _ from: CGFloat, _ to: CGFloat) -> CGFloat {
            screen(word.x, from).press(forDuration: 0.02, thenDragTo: screen(word.x, to), withVelocity: 300, thenHoldForDuration: 0.2)
            pause(1); shot(name)
            return place("hao").map { $0.y - word.y } ?? 999
        }
        let near = [way("t2-down", word.y, word.y + 60), way("t3-up", word.y, word.y - 60)]
        say(near.allSatisfy { abs($0) < 6 }, "a finger at the word leaves the text where it is, by \(near)")
        // The word is in the text's last line, so there is only something to scroll to above it.
        let far = way("t4-far-down", word.y - 150, word.y - 70), back = way("t5-far-up", word.y - 70, word.y - 150)
        say(far > 40, "one a few lines away scrolls it, by \(far) and then \(back)")
        app.keys["空格"].firstMatch.tap(); pause(1); shot("t6-chosen")
    }
    /// Whether a file of the app has a text, such as its database.
    func kept(_ text: String) -> Bool {
        let folder = env["DATA"]! + "/Library/Application Support/Flectar"
        let files = (try? FileManager.default.contentsOfDirectory(atPath: folder)) ?? []
        return files.contains { name in
            guard let data = try? Data(contentsOf: URL(fileURLWithPath: folder + "/" + name)) else { return false }
            return data.range(of: Data(text.utf8)) != nil
        }
    }
    /// A form's button takes the focus, which ends the word that isn't finished. What it saves has the word whole.
    func test2Title() {
        start("apple", "system")
        tap(127, -50, wait: 1.8); new("apple")
        guard let title = place("Event title") else { say(false, "the event's title"); shot("u-none"); return }
        guard chinese("u", title.y) else { return }
        type("nihaoma"); shot("u1-word")
        say(!kept("nihaoma"), "nothing is saved before")
        press("Create", scrolls: 0, wait: 2.5); shot("u2-saved")
        closed("the calendar after Create"); say(kept("nihaoma"), "the new event has the word whole")
    }
    /// The app finishes a word itself as it is hidden, to keep the message. follow.sh then looks for the word in what
    /// was kept: the keyboard's thin spaces between the syllables must not be in it.
    func test3Hidden() {
        start("apple", "system"); new("apple")
        guard let subject = place("Subject") else { say(false, "the composer's rows"); shot("no-composer"); return }
        guard chinese("s", subject.y + 90) else { return }
        type("nihaoma"); shot("s1-word")
        XCUIDevice.shared.press(.home); pause(4); shot("s2-home")
        app.activate(); pause(2.5); shot("s3-back")
        type("w"); shot("s4-typed")
    }
    func test2Description() {
        start("apple", "system")
        tap(127, -50, wait: 1.8); new("apple"); guard press("Add a description", scrolls: 12, wait: 2) else { return }
        guard let keys = keyboard("the description") else { say(false, "the description's keyboard"); shot("r-none"); return }
        // The field with the cursor, a little above the keyboard or where the words were.
        fingers("r", place("Add a description")?.y ?? keys.minY - 40)
    }
}
