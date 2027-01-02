// Text edited by touch in the app itself: iOS's own menu, its handles and magnifying glass, and what is pasted.
import UIKit
import XCTest

final class EditTests: FollowCase {
    let look = "apple"
    var system: XCUIApplication { XCUIApplication(bundleIdentifier: "com.apple.springboard") }
    /// What iOS's menu at a text offers now.
    var offered: [String] { app.menuItems.allElementsBoundByIndex.map(\.label) }
    func menu(_ what: String, has: [String] = [], not: [String] = []) {
        let all = offered
        let good = has.allSatisfy(all.contains) && !not.contains { all.contains($0) } && (!has.isEmpty || !not.isEmpty || all.isEmpty)
        say(good, "\(what): the menu has \(all)")
    }
    /// Chooses an entry, which may be on a further page of the menu.
    func take(_ title: String) {
        let entry = app.menuItems[title].firstMatch, item = entry.exists ? entry : app.buttons[title].firstMatch
        // The arrow at the menu's end, which has no name there, opens a list of all.
        if !item.exists, let last = app.menuItems.allElementsBoundByIndex.map({ $0.frame }).max(by: { $0.maxX < $1.maxX }) {
            screen(last.maxX + 18, last.midY).tap(); pause(1.2); shot("list-\(title.prefix(8))")
        }
        guard item.exists else { say(false, "\"\(title)\" among \(offered)"); shot("missing-\(title.prefix(8))"); return }
        item.tap(); pause(1.2)
        // iOS asks when an app reads what another one has copied without the menu's own Paste.
        let question = system.alerts.firstMatch
        say(!question.exists, "\(title) without a question of iOS\(question.exists ? ": \(question.label)" : "")")
        if question.exists { shot("question"); question.buttons.element(boundBy: 0).tap(); pause(1) }
    }
    func twice(_ p: CGPoint) { screen(p.x, p.y).doubleTap(); pause(1.2) }
    /// A new message with the cursor in its text.
    func write(_ text: String) {
        start(look, "system"); new(look)
        guard let subject = place("Subject") else { say(false, "the composer's rows"); shot("no-composer"); return }
        screen(size.width / 2, subject.y + 90).tap(); pause(1.6)
        if text != "" { type(text) }
    }
    /// A word by two taps, Copy and Paste, a handle and the magnifying glass.
    func test1Words() {
        write("alpha beta gamma"); shot("w0-typed")
        guard let beta = place("beta") else { say(false, "the words that were typed"); return }
        twice(beta); shot("w1-word"); menu("two taps on a word", has: ["Cut", "Copy"])
        take("Copy"); shot("w2-copied"); menu("after Copy")
        // The cursor goes behind the text, and the menu comes with a tap where it is.
        screen(size.width - 40, beta.y).tap(); pause(1.2); menu("a tap behind the text"); shot("w3-behind")
        screen(size.width - 40, beta.y).tap(); pause(1.2); menu("a second one there", has: ["Paste"]); shot("w4-menu")
        take("Paste"); shot("w5-pasted"); stands("gammabeta", "what was copied comes back")
        twice(beta); shot("w6-word")
        // The round end of the second handle hangs below the word's end.
        let end = CGPoint(x: beta.x + 19, y: beta.y + 17)
        film("w7-dragged") {
            screen(end.x, end.y).press(forDuration: 0.1, thenDragTo: screen(end.x + 45, end.y), withVelocity: 60, thenHoldForDuration: 1.6)
        }
        pause(1); shot("w8-handle"); menu("a dragged handle", has: ["Cut", "Copy"])
        // A finger that is held beside the selection has the cursor come to it, and one that rests there opens the
        // menu. The word's start is too far from the selection's handle for a finger to take that.
        guard let alpha = place("alpha") else { say(false, "the first word"); return }
        film("w9-held") { screen(alpha.x - 13, alpha.y).press(forDuration: 1.6) }
        pause(1); shot("w10-after"); menu("a held finger")
        screen(alpha.x - 13, alpha.y).press(forDuration: 0.2); pause(1.2); menu("a finger at the cursor", has: ["Paste"])
        take("Select All"); shot("w11-all")
    }
    /// A word that iOS would correct, and then two taps on another one before that is done.
    func test2Correction() {
        write("alpha beta gamma"); type(" teh"); shot("y0-typed")
        guard let beta = place("beta") else { say(false, "the words that were typed"); return }
        twice(beta); shot("y1-word"); menu("two taps beside a word that isn't finished", has: ["Cut", "Copy"])
        type("x"); shot("y2-over")
        // The cursor would hide a letter from the Mac that reads the screen.
        screen(size.width - 40, beta.y).tap(); pause(1.2)
        stands("alpha x gamma", "what is typed takes the place of the word tapped")
    }
    /// A word that iOS has corrected, and a finger that slides down below the line that it was held in.
    func test5Drag() {
        // The start of a long word is too far from the cursor for a finger to take that along.
        write("hello"); type(" definately "); pause(1.5); shot("v0-corrected")
        guard let word = place("definitely") else { say(false, "definately is corrected"); return }
        screen(word.x - 27, word.y).tap(); pause(1.2); type("z"); shot("v1-tapped")
        screen(size.width - 40, word.y).tap(); pause(1.2)
        say(place("zdef") != nil || place("definitely") == nil, "a tap on the corrected word has the cursor go there")
        write("alpha beta gamma"); type("\nsecond line here\n"); shot("v2-lines")
        guard let beta = place("beta") else { say(false, "the first line"); return }
        film("v3-down") {
            screen(beta.x, beta.y).press(forDuration: 0.9, thenDragTo: screen(beta.x, beta.y + 34), withVelocity: 60, thenHoldForDuration: 1.2)
        }
        pause(1); type("x"); shot("v4-typed")
        say(place("beta") == nil, "what is typed goes into the word that the finger was held on"); stands("second line here", "the line below the finger is as it was")
        // The cursor doesn't blink while the glass shows it.
        write("alpha beta gamma")
        guard let gamma = place("gamma") else { say(false, "the words to rest at"); return }
        screen(gamma.x + 70, gamma.y).tap(); pause(1.4); shot("v5-tapped")
        film("v6-rests") { screen(gamma.x + 26, gamma.y).press(forDuration: 3.8) }
        pause(1.2); shot("v7-lifted")
    }
    /// Opens the menu in a message that has no text yet.
    func ask() {
        guard let subject = place("Subject") else { say(false, "the composer's rows"); return }
        screen(size.width - 40, subject.y + 90).tap(); pause(1.2)
        if offered.isEmpty { screen(size.width - 40, subject.y + 90).tap(); pause(1.2) }
    }
    /// What another app has copied, with its formatting and without, and a picture.
    func test3Formatted() {
        let html = "<p>Some <b>bold words</b>, <i>slanted ones</i> and <a href=\"https://example.com\">a link</a>.</p><ul><li>First point</li><li>Second point</li></ul>"
        let plain = "Some bold words, slanted ones and a link.\nFirst point\nSecond point"
        func copy() { UIPasteboard.general.setItems([["public.html": Data(html.utf8), "public.utf8-plain-text": plain]]) }
        copy(); write(""); ask(); shot("z0-menu"); menu("formatted text to paste", has: ["Paste", "Paste and Match Style"])
        take("Paste"); shot("z1-formatted"); stands("bold words", "what is pasted")
        // With a word selected the menu is longer than the screen, and the button at its end opens all of it.
        if let word = place("slanted") {
            twice(word); shot("z4-long")
            if let last = app.menuItems.allElementsBoundByIndex.map({ $0.frame }).max(by: { $0.maxX < $1.maxX }) {
                screen(last.maxX + 18, last.midY).tap(); pause(1.2); shot("z5-list")
                note("the whole menu: \(offered), buttons \(app.buttons.allElementsBoundByIndex.map(\.label))")
                take("Paste and Match Style"); shot("z6-over"); say(place("slanted", 2) == nil, "what is pasted takes the word's place")
            }
        }
        write(""); copy(); ask()
        take("Paste and Match Style"); shot("z2-plain"); stands("bold words", "what is pasted without its formatting")
        // What the app copies itself has both.
        guard let word = place("bold") else { return }
        twice(word); take("Copy")
        note("the app has copied \(UIPasteboard.general.types)")
        let form = UIGraphicsImageRendererFormat(); form.scale = 1
        UIPasteboard.general.image = UIGraphicsImageRenderer(size: CGSize(width: 120, height: 60), format: form).image { UIColor.systemOrange.setFill(); $0.fill(CGRect(x: 0, y: 0, width: 120, height: 60)) }
        write(""); ask(); menu("a picture to paste", has: ["Paste"]); take("Paste"); shot("z3-picture")
        // The first touch in a new message is a held finger. It trembles, as one does.
        copy(); start(look, "system"); new(look)
        guard let subject = place("Subject") else { say(false, "the composer's rows"); return }
        let middle = size.width / 2, row = subject.y + 90
        screen(middle, row).press(forDuration: 0.9, thenDragTo: screen(middle + 3, row + 2), withVelocity: .slow, thenHoldForDuration: 0.1)
        pause(1.2); shot("z7-held"); menu("a finger held first in a new message", has: ["Paste", "Paste and Match Style"])
        take("Paste"); shot("z8-pasted"); stands("bold words", "what that menu pastes")
        // The cursor is at the text's end now. A finger held below the text later finds it there again.
        guard high > 700 else { return }
        screen(middle, subject.y).tap(); pause(1.5)
        hold(middle, edge - 110, for: 0.9); shot("z9-held-below")
        menu("one held where the message's cursor was", has: ["Paste", "Paste and Match Style"])
        screen(middle, subject.y).tap(); pause(1.5)
        hold(middle, edge - 135, for: 0.9); shot("z10-held-higher")
        menu("one held a little higher", has: ["Paste", "Paste and Match Style"])
    }
    /// The margin around a message's text belongs to the text.
    func test3Margin() {
        write("alpha beta gamma")
        guard let alpha = place("alpha"), let subject = place("Subject") else { say(false, "the words that were typed"); return }
        screen(size.width / 2, subject.y).tap(); pause(1.4)
        tap(5, alpha.y); type("z"); shot("n0-left"); stands("zalpha", "a tap in the left margin is for the line's start")
        screen(size.width / 2, subject.y).tap(); pause(1.4)
        tap(-5, alpha.y); type("x"); shot("n1-right"); stands("gammax", "one in the right margin is for its end")
    }
    /// A field that the keyboard leaves in sight stays where it is as that comes up. iOS 27 doesn't say where the
    /// keyboard comes from.
    func test9Stays() {
        start(look, "system"); tap(127, -50, wait: 1.8); new(look)
        guard let row = place("Add a location") else { say(false, "the event's location"); shot("p-none"); return }
        note("a new event has \(keyboard("a new event") == nil ? "no keyboard" : "the keyboard")"); shot("p0-before")
        film("p1-tapped") { screen(row.x, row.y).tap(); Thread.sleep(forTimeInterval: 1.8) }
        pause(1); shot("p2-after")
        say(keyboard("the location") != nil, "the location has the keyboard")
        guard let was = place("LOCATION", in: "p0-before"), let now = place("LOCATION") else { say(false, "the row's heading"); return }
        say(abs(was.y - now.y) < 3, "the row stays where it was, \(Int(was.y)) and then \(Int(now.y))")
    }
    /// The subject is one of Slint's own fields, and the letters of a password can't be copied.
    func test4Fields() {
        start(look, "system"); new(look)
        guard let subject = place("Subject") else { say(false, "the composer's rows"); return }
        screen(size.width / 2, subject.y).tap(); pause(1.4); type("one two three"); shot("s0-typed")
        guard let two = place("two") else { say(false, "the subject"); return }
        twice(two); shot("s1-word"); menu("two taps in the subject", has: ["Cut", "Copy"])
        take("Cut"); shot("s2-cut"); say(place("two") == nil, "Cut takes the word away")
        turn(true); shot("s3-side"); turn(false)
    }
    /// An open message, copied by the bar at its text and pasted into a new one. follow.sh makes the mail with a list.
    func test6Copied() {
        start(look, "packing"); first(); shot("x0-open")
        guard let tent = place("tent") else { say(false, "the message with a list"); return }
        hold(tent.x, tent.y, for: 0.9); shot("x1-word"); stands("Explain", "the bar at a held word")
        press("Select all", scrolls: 0, wait: 1.2); shot("x2-all")
        press("Copy", scrolls: 0, wait: 1.5); shot("x3-copied")
        let kinds = UIPasteboard.general.types
        say(kinds.contains("public.html") && kinds.contains { $0.contains("plain-text") }, "a copied message has its formatting and its text alone: \(kinds)")
        tap(33, bar, wait: 2); new(look); ask(); shot("x4-menu")
        menu("a copied message to paste", has: ["Paste", "Paste and Match Style"])
        take("Paste"); shot("x5-pasted")
        line("Gas stove", "two rings", same: true, "the rows of its table")
        text(-260); text(-260); shot("x6-beginning")
        stands("warm blankets", "what was copied"); stands("2. Pack the tent", "with the numbers of its list")
        // A word alone is copied as a word, and no line comes with it.
        if let word = place("blankets") {
            twice(word); take("Copy")
            note("a word copied in a message that is written: \(UIPasteboard.general.types)")
        }
    }
    /// The cursor goes to another row and comes back to a message that still shows what was selected.
    func test5Returns() {
        write("alpha beta gamma")
        guard let beta = place("beta"), let subject = place("Subject") else { say(false, "the words that were typed"); shot("b0-typed"); return }
        twice(beta); shot("b1-word"); menu("two taps on a word", has: ["Cut", "Copy"])
        screen(size.width - 60, subject.y).tap(); pause(1.6); shot("b2-subject")
        screen(beta.x, beta.y).tap(); pause(1.6); shot("b3-back"); menu("one tap back on the word that still shows as selected")
        type("z"); pause(0.6); shot("b4-typed"); stands("beta", "a letter goes beside the word, which stays")
        // By the keyboard's own key the cursor comes back without a tap, and what is typed takes the word's place.
        write("alpha beta gamma")
        twice(beta); screen(size.width - 60, subject.y).tap(); pause(1.6)
        returnKey.tap(); pause(1.6); shot("b5-return"); type("z"); pause(0.6); shot("b6-over")
        say(place("beta") == nil, "after Return in the subject the word is still selected, so a letter takes its place")
    }
    /// A tap on a long selection leaves the text where it is.
    func test5Selected() {
        UIPasteboard.general.string = (1...60).map { "Row number \($0)" }.joined(separator: "\n")
        write(""); ask(); take("Paste"); shot("c0-pasted")
        screen(size.width - 40, edge - 130).tap(); pause(1.2)
        if !offered.contains("Select All") { screen(size.width - 40, edge - 130).tap(); pause(1.2) }
        take("Select All"); shot("c1-all")
        text(-260); text(-260); shot("c2-up")
        // The menu covers some rows after the tap, so all that showed before it are looked for.
        var rows: [Int: CGPoint] = [:]
        for row in stride(from: 20, through: 58, by: 3) { if let p = place("number \(row)", in: "c2-up") { rows[row] = p } }
        guard let middle = rows.values.sorted(by: { $0.y < $1.y }).dropFirst(rows.count / 2).first else { say(false, "a row of the text"); return }
        screen(middle.x, middle.y).tap(); pause(1.6); shot("c3-tapped")
        menu("a tap on what is selected", has: ["Cut", "Copy"])
        var moved: [CGFloat] = []
        for (row, p) in rows { if let now = place("number \(row)", in: "c3-tapped") { moved.append(abs(now.y - p.y)) } }
        say(!moved.isEmpty && moved.max()! < 4, "a tap on the selection leaves the rows where they were, \(moved.count) of \(rows.count) by \(Int(moved.max() ?? 999)) at most")
        // Behind a row's last letter the ground shows as selected too.
        screen(size.width - 60, middle.y).tap(); pause(1.6); shot("c4-beside")
        note("after a tap beside a row's letters the menu has \(offered)")
    }
    /// The message gets the cursor by the keyboard's own key, and a finger held there finds what can be pasted.
    func test5Given() {
        let html = "<p>Some <b>bold words</b></p>"
        UIPasteboard.general.setItems([["public.html": Data(html.utf8), "public.utf8-plain-text": "Some bold words"]])
        start(look, "system"); new(look)
        type("ana\n"); shot("g0-recipient"); stands("ana", "the recipient")
        // With nothing typed, the keyboard's Delete is for the last recipient. The first one chooses it.
        let delete = app.keys["delete"].firstMatch
        if delete.exists {
            delete.tap(); pause(1); shot("g1-chosen"); delete.tap(); pause(1); shot("g2-gone")
            say(place("ana") == nil, "Delete takes the last recipient away")
        } else { say(false, "the keyboard's Delete") }
        type("ana\n"); type("\n"); type("topic\n"); pause(1); shot("g3-text")
        guard let subject = place("topic") else { say(false, "the subject"); return }
        hold(24, subject.y + 70, for: 0.9); shot("g4-held"); menu("a finger held in a message that got the cursor by Return", has: ["Paste", "Paste and Match Style"])
    }
    /// The app's own corrections come up for a word that is misspelled, and iOS's menu keeps away.
    func test5Spelling() {
        UIPasteboard.general.string = "One speling mistake here"
        write(""); ask(); take("Paste"); pause(2); shot("h0-pasted")
        // Its red line hides the word from the Mac that reads the screen, so it is found between its neighbours.
        guard let one = place("One"), let mistake = place("mistake") else { say(false, "the words beside the misspelled one"); return }
        let word = CGPoint(x: (one.x + mistake.x) / 2, y: one.y)
        func offers(_ name: String) {
            film(name) { screen(word.x, word.y).tap(); Thread.sleep(forTimeInterval: 1.4) }
            pause(0.6); shot(name + "-after")
            say(entry("Add to dictionary").exists || place("Add to dictionary") != nil, "\(name): the app's own corrections are open")
            say(!offered.contains("Select All"), "\(name): iOS's menu isn't, \(offered)")
            tap(24, 120, wait: 1.4)
        }
        // The second tap comes where the cursor is already.
        offers("h1-first"); offers("h2-again")
    }
    /// The keyboard goes with the last field it was for, and comes with the next one.
    func test7Goes() {
        start(look, "system"); new(look)
        say(keyboard("a new message") != nil, "a new message has the keyboard"); shot("k0-message")
        tap(-27, bar, wait: 2.2); shot("k1-closed"); closed("a message that is closed")
        guard let search = place("Search mail") else { say(false, "the list's search"); return }
        screen(search.x, search.y).tap(); pause(1.8)
        say(keyboard("the search") != nil, "a tap into the search brings the keyboard"); shot("k2-search")
        type("ana\n"); pause(1.2); shot("k3-found"); closed("the search after its own key")
        // Two quick taps on the word bring the keyboard back, and iOS's menu comes with it.
        for round in 1...3 {
            screen(search.x - 27, search.y).doubleTap(); pause(1.6); shot("k3-quick\(round)")
            menu("two quick taps that bring the keyboard, \(round)", has: ["Cut", "Copy"])
            type("\n"); pause(1.4); closed("the search once more")
        }
        start(look, "system"); settings("Accounts"); press("Add mail account", wait: 2.5)
        press("Usually your email"); say(keyboard("a form") != nil, "a form's field has the keyboard"); shot("k4-form")
        press("Cancel", -1, scrolls: 0, wait: 2.2); shot("k5-left"); closed("a form that is left")
    }
    /// The keyboard goes as the menu of "More options" opens. This is to look at.
    func test8Menu() {
        write("alpha beta gamma")
        guard keyboard("before the menu") != nil else { say(false, "the message has the keyboard"); return }
        shot("m0-before"); guard options("m1-open") else { return }
        say(entry("Discard").exists, "the menu of the composer opens"); let open = keyboard("with the menu open")
        tap(24, 120, wait: 2.2); shot("m2-beside")
        let after = keyboard("after a tap beside it")
        note("the keyboard \(open == nil ? "goes" : "stays") as the menu opens and \(after == nil ? "stays away" : "is there") after it")
        stands("alpha beta gamma", "the text is as it was")
    }
}
