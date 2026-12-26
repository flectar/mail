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
        snap("\(i)4-held", after: 1.1)
        screen(word.x - 14, word.y).press(forDuration: 2); pause(1); watch("\(i)5-after")
        snap("\(i)6-dragged", after: 1.6)
        screen(word.x - 14, word.y).press(forDuration: 0.6, thenDragTo: screen(word.x + 40, word.y), withVelocity: 60, thenHoldForDuration: 1.2)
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
        tap(127, -50, wait: 1.8); new("apple"); press("Add a description", wait: 2)
        guard let keys = keyboard("the description") else { say(false, "the description's keyboard"); shot("r-none"); return }
        // The field with the cursor, a little above the keyboard or where the words were.
        fingers("r", place("Add a description")?.y ?? keys.minY - 40)
    }
}
