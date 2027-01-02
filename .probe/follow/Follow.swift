// The pages with a field on an iPhone, upright and held sideways, with real touches.
import UIKit
import XCTest

final class FollowTests: FollowCase {
    let look = "apple"
    /// Return goes from To to Subject and on to the text, which shows beside the keyboard of a phone held sideways.
    func test1Return() {
        start(look, "system"); new(look)
        type("ana\n"); type("\n"); type("lunch\n"); type("hello"); shot("a1-text")
        line("Subject", "lunch", same: true, "Return goes on to Subject"); line("Subject", "hello", same: false, "and on to the text")
        turn(true); shot("a2-side"); keyboard("a2"); stands("hello", "the line being typed shows sideways")
        type("side"); shot("a3-side-typed"); stands("helloside", "and what is typed there")
        turn(false); shot("a4-upright")
    }
    /// The strip of text above the keyboard, with the cursor in To.
    func test2Strip() {
        start(look, "system"); new(look)
        turn(true); shot("b1-to")
        press("Write your message", scrolls: 0)
        type("tapped"); shot("b2-text"); stands("tapped", "a tap into the strip of text goes to the text")
        turn(false); shot("b3-upright"); line("Subject", "tapped", same: false, "which shows when the phone stands again")
    }
    /// The lines of an event's description.
    func test3Description() {
        start(look, "system")
        tap(127, -50, wait: 1.8); new(look); type("picnic")
        press("Add a description", scrolls: 12, wait: 2); shot("c1-description")
        type(String(repeating: "la\n", count: 11)); type("last"); shot("c2-lines"); keyboard("c2"); stands("last", "the line being typed shows")
        turn(true); shot("c3-side"); keyboard("c3"); stands("last", "and with the phone on its side")
        type("side"); shot("c4-side-typed"); stands("lastside", "and what is typed there")
        turn(false); shot("c5-upright")
    }
    /// An open message's labels, the folders it can go to, and Snooze.
    func test4Lists() {
        for (n, entry, search) in [("d", "Manage labels", "Search labels"), ("e", "Move to…", "Search folders"), ("f", "Snooze…", "")] {
            start(look, "system"); first(); more(look, entry); shot("\(n)1-\(entry.prefix(6))")
            closed("\(entry) opens")
            if n == "e", let row = place("Spam") {
                // A finger on a row, which then scrolls instead of choosing it.
                film("e0-pressed") {
                    screen(row.x, row.y).press(forDuration: 2.2, thenDragTo: screen(row.x, row.y + 150), withVelocity: .default, thenHoldForDuration: 0.2)
                }
                pause(1)
            }
            turn(true); shot("\(n)2-side")
            if search != "" {
                press(search, scrolls: 0); shot("\(n)3-keyboard"); say(keyboard("\(n)3") != nil, "\(entry): a tap into the search opens it")
                type("a"); shot("\(n)4-typed")
            } else {
                scroll(80); scroll(80); scroll(80); shot("\(n)3-end")
            }
            turn(false); shot("\(n)5-upright")
        }
    }
    /// The month with the phone on its side.
    func test5Month() {
        start(look, "system")
        tap(127, -50, wait: 1.8); press("Month", scrolls: 0); shot("g1-month")
        turn(true); shot("g2-side"); scroll(110); shot("g3-scrolled"); scroll(150); scroll(150); scroll(150); shot("g4-end")
        scroll(-60); shot("g5-bars"); turn(false); shot("g6-upright")
    }
    /// Connecting an account, and the folders of one.
    func test6Account() {
        start(look, "system"); settings("Accounts"); shot("h2-accounts")
        press("Add mail account", wait: 2.5); shot("h3-form")
        turn(true); shot("h4-side"); press("Usually your email"); keyboard("h5"); shot("h5-username")
        type("someone"); shot("h6-typed"); stands("someon", "what is typed into the form shows")
        turn(false); shot("h7-upright")
    }
    func test7Folders() {
        start(look, "system"); settings("Accounts")
        press("Choose", by: "Which folders show"); shot("k1-folders")
        turn(true); shot("k2-side"); for _ in 0..<6 { scroll(150) }; shot("k3-end")
        turn(false); shot("k4-upright")
    }
    /// A finger that scrolls a long draft leaves the cursor and the keyboard alone, even one that rests before it moves.
    func test8Draft() {
        start(look, "system"); first(); more(look, "Edit as new"); shot("m1-opened")
        for _ in 0..<20 where place("You are receiving") == nil { text(400) }
        press("Unsubscribe", -1, scrolls: 0); shot("m2-tapped"); keyboard("m2")
        type("zebra"); shot("m3-typed"); stands("zebra", "the line being typed shows above the keyboard")
        for _ in 0..<20 where place("Roadmap contract") == nil { text(-300, rest: 0.25) }
        shot("m4-start"); stands("Roadmap contract", "the draft scrolls to its start beside the keyboard")
        say(keyboard("m4") != nil, "the keyboard stays")
        type("yak"); shot("m5-typed"); stands("zebrayak", "the cursor stayed where it was")
    }
    /// A long list gives as it is pulled down at its top, and comes back.
    func test9Pull() {
        start(look, "system"); new(look)
        guard let subject = place("Subject") else { say(false, "the composer's rows"); shot("n0-composer"); return }
        // The row of tools goes sideways, and what can be inserted is at its end.
        let tools = subject.y + 43, templates = entry("Email template…")
        for _ in 0..<4 { screen(size.width - 170, tools).press(forDuration: 0.05, thenDragTo: screen(24, tools), withVelocity: .default, thenHoldForDuration: 0.1); pause(0.6) }
        shot("n0-tools")
        // "+" stands beside "Plain text", which would take the tools away.
        for x in stride(from: size.width - 185, to: 60, by: -34) where !templates.exists { screen(x, tools).tap(); pause(1.4) }
        guard templates.exists else { say(false, "an entry for the templates"); shot("n0-none"); return }
        shot("n0-menu"); templates.tap(); pause(2); shot("n1-templates")
        let rest = place("Apple")
        film("n2-pulled") {
            screen(size.width / 2, size.height * 0.4).press(forDuration: 0.05, thenDragTo: screen(size.width / 2, size.height * 0.4 + 180), withVelocity: .default, thenHoldForDuration: 5)
        }
        pause(1.5); shot("n3-let-go")
        let pulled = place("Apple", in: "n2-pulled"), back = place("Apple")
        guard let rest, let pulled, let back else { say(false, "the first template in all three pictures"); return }
        say(pulled.y - rest.y > 25, "the list gives as it is pulled, by \(Int(pulled.y - rest.y))")
        say(abs(back.y - rest.y) < 2, "and comes back, to \(Int(back.y)) from \(Int(rest.y))")
        scroll(300); shot("n4-scrolled"); say(place("Apple") == nil, "it scrolls as before")
    }
    /// A finger that rests on a select and then scrolls opens nothing. The list opens as a finger lifts there.
    func testASelect() {
        start(look, "system"); tap(127, -50, wait: 1.8); new(look)
        let first = entry("Daily")
        for _ in 0..<12 where (place("Does not repeat")?.y ?? 0) < bar + 130 { scroll(160) }
        shot("o0-event")
        guard let chosen = place("Does not repeat") else { say(false, "how often the event repeats"); return }
        screen(chosen.x, chosen.y).press(forDuration: 0.3, thenDragTo: screen(chosen.x, chosen.y - 90), withVelocity: .slow, thenHoldForDuration: 0.3); pause(1.5)
        shot("o1-scrolled"); say(!first.exists, "a slow scroll from the select opens no list")
        guard let now = place("Does not repeat") else { say(false, "the select after it"); return }
        say(chosen.y - now.y > 30, "and the form went along by \(Int(chosen.y - now.y))")
        screen(now.x, now.y).press(forDuration: 0.4); pause(1.8); shot("o2-held"); say(first.exists, "a finger that lifts there opens it")
        guard first.exists else { return }
        first.tap(); pause(1.8); shot("o3-chosen"); stands("Daily", "what was chosen")
        guard let again = place("Daily") else { return }
        screen(again.x, again.y).tap(); pause(1.8); shot("o4-tapped"); say(entry("Weekly").exists, "a quick tap opens it as well")
    }
}

/// The keyboard as it comes, filmed whole. A page that jumps then stands still again before a test can look at it.
final class RiseTests: FollowCase {
    /// The form for an account, where nothing has the cursor at first.
    func test1Form() {
        // The first keyboard of a new phone explains itself.
        start("apple", "system"); new("apple"); keyboard("the first one")
        start("apple", "system"); settings("Accounts"); press("Add mail account", wait: 2.5); shot("y0-form")
        guard let field = place("Usually your email") else { return say(false, "the fields of the form") }
        film("y1-form") { screen(field.x, field.y).tap(); pause(2) }
        shot("y2-form"); say(keyboard("y2") != nil, "a tap into the form opens it"); stands("Password or app", "the field after it")
    }
    /// A new message has the cursor in its first field as it opens.
    func test2Message() {
        start("apple", "system")
        film("y3-message") { new("apple"); pause(1) }
        shot("y4-message"); say(keyboard("y4") != nil, "a new message opens it"); stands("Save draft", "the row with Send")
    }
}

/// The key that puts an iPad's keyboard away leaves a long message where it was scrolled to.
final class PadFollowTests: FollowCase {
    /// Moves the text of the message up by up to 200 points, or down below 0. It is written in a card in the middle of
    /// the page, which moves as the keyboard goes, and the finger stays inside the text for both.
    func move(_ by: CGFloat, rest: TimeInterval = 0.05) {
        let from = high * (by > 0 ? 0.59 : 0.445)
        screen(wide / 2, from).press(forDuration: rest, thenDragTo: screen(wide / 2, from - by), withVelocity: .slow, thenHoldForDuration: 0.3)
        pause(0.8)
    }
    func test1Stays() {
        start("apple", "system")
        tap(595, 101, wait: 2.5); tap(wide / 2, high * 0.5)
        type("first\n"); type(String(repeating: "a\n", count: 40)); type("last"); shot("p1-end"); stands("last", "the end shows")
        for _ in 0..<8 { move(-200) }
        shot("p2-start"); stands("first", "the message scrolls to its start")
        let away = app.buttons["Hide keyboard"].firstMatch
        guard away.waitForExistence(timeout: 2) else { say(false, "the key that hides the keyboard"); return }
        away.tap(); pause(2); shot("p3-away"); closed("after its key"); stands("first", "and stays there as the keyboard goes")
        move(200, rest: 0.25); shot("p4-slow"); closed("a finger that rests before it scrolls")
        move(-200, rest: 0.25); closed("and back"); tap(wide / 2, high * 0.55)
        // The keyboard of a busy Mac takes its time.
        _ = app.keyboards.firstMatch.waitForExistence(timeout: 8); pause(1.5); shot("p5-tapped")
        say(keyboard("p5") != nil, "a tap brings the keyboard back")
    }
    /// Turned with the keyboard there, which then comes again on a page that lies on its side. The row with Send stays above it.
    func test2Turned() {
        start("apple", "system")
        tap(595, 101, wait: 2.5); tap(wide / 2, high * 0.5); type("hello"); shot("t0-typed")
        for (n, side) in [true, false, true].enumerated() {
            let how = side ? "on its side" : "upright"
            turn(side); shot("t\(n + 1)-turned")
            say(keyboard("t\(n + 1)") != nil, "the keyboard is there, \(how)")
            stands("Save draft", "the row with Send, \(how)"); stands("hello", "the text, \(how)")
        }
        let away = app.buttons["Hide keyboard"].firstMatch
        guard away.waitForExistence(timeout: 3) else { return say(false, "the key that hides the keyboard, on its side") }
        away.tap(); pause(2.5); shot("t4-away"); closed("after its key, on its side"); stands("Save draft", "the row with Send without a keyboard")
        press("hello"); _ = app.keyboards.firstMatch.waitForExistence(timeout: 8); pause(1.5); shot("t5-again")
        say(keyboard("t5") != nil, "a tap brings it back on its side"); stands("Save draft", "the row with Send as it came again")
        turn(false)
    }
}
