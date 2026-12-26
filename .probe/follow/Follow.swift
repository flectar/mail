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
        turn(true); shot("b1-to"); let end = edge
        screen(size.width / 2, end - 12).tap(); pause(1.6)
        type("tapped"); shot("b2-text"); stands("tapped", "a tap into the strip of text goes to the text")
        turn(false); shot("b3-upright"); line("Subject", "tapped", same: false, "which shows when the phone stands again")
    }
    /// The lines of an event's description.
    func test3Description() {
        start(look, "system")
        tap(127, -50, wait: 1.8); new(look); type("picnic")
        press("Add a description", wait: 2); shot("c1-description")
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
                snap("e0-pressed", after: 1.2)
                screen(row.x, row.y).press(forDuration: 2.2, thenDragTo: screen(row.x, row.y + 150), withVelocity: .default, thenHoldForDuration: 0.2)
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
        type("someone"); shot("h6-typed"); stands("someone", "what is typed into the form shows")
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
        for _ in 0..<12 where place("You are receiving") == nil { scroll(400) }
        press("Unsubscribe", -1, scrolls: 2); shot("m2-tapped"); keyboard("m2")
        type("zebra"); shot("m3-typed"); stands("zebra", "the line being typed shows above the keyboard")
        for _ in 0..<14 where place("Roadmap contract") == nil { scroll(-300, rest: 0.25) }
        shot("m4-start"); stands("Roadmap contract", "the draft scrolls to its start beside the keyboard")
        say(keyboard("m4") != nil, "the keyboard stays")
        type("yak"); shot("m5-typed"); stands("zebrayak", "the cursor stayed where it was")
    }
    /// A long list gives as it is pulled down at its top, and comes back.
    func test9Pull() {
        start(look, "system"); new(look)
        guard let save = place("Save draft") else { say(false, "the composer's buttons"); shot("n0-composer"); return }
        screen(size.width - 22, save.y).tap(); pause(1.6); shot("n0-menu")
        let templates = entry("Email templates")
        guard templates.waitForExistence(timeout: 2) else { say(false, "an entry for the templates"); return }
        templates.tap(); pause(2); shot("n1-templates")
        let rest = place("Apple")
        snap("n2-pulled", after: 1.8)
        screen(size.width / 2, size.height * 0.4).press(forDuration: 0.05, thenDragTo: screen(size.width / 2, size.height * 0.4 + 180), withVelocity: .default, thenHoldForDuration: 5)
        pause(1.5); shot("n3-let-go")
        let pulled = place("Apple", in: "n2-pulled"), back = place("Apple")
        guard let rest, let pulled, let back else { say(false, "the first template in all three pictures"); return }
        say(pulled.y - rest.y > 25, "the list gives as it is pulled, by \(Int(pulled.y - rest.y))")
        say(abs(back.y - rest.y) < 2, "and comes back, to \(Int(back.y)) from \(Int(rest.y))")
        scroll(300); shot("n4-scrolled"); say(place("Apple") == nil, "it scrolls as before")
    }
}

/// The key that puts an iPad's keyboard away leaves a long message where it was scrolled to.
final class PadFollowTests: FollowCase {
    func test1Stays() {
        start("apple", "system")
        tap(595, 101, wait: 2.5); tap(wide / 2, high * 0.5)
        type("first\n"); type(String(repeating: "a\n", count: 40)); type("last"); shot("p1-end"); stands("last", "the end shows")
        for _ in 0..<8 { scroll(-400) }
        shot("p2-start"); stands("first", "the message scrolls to its start")
        let away = app.buttons["Hide keyboard"].firstMatch
        guard away.waitForExistence(timeout: 2) else { say(false, "the key that hides the keyboard"); return }
        away.tap(); pause(2); shot("p3-away"); closed("after its key"); stands("first", "and stays there as the keyboard goes")
        scroll(200, rest: 0.25); shot("p4-slow"); closed("a finger that rests before it scrolls")
        scroll(-400, rest: 0.25); closed("and back"); tap(wide / 2, high * 0.6); shot("p5-tapped")
        say(keyboard("p5") != nil, "a tap brings the keyboard back")
    }
}
