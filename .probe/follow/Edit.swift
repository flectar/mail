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
        if !item.exists, let next = app.menuItems.allElementsBoundByIndex.last(where: { ["Forward", "Show more items", "Next"].contains($0.label) }) { next.tap(); pause(0.8) }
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
        screen(size.width - 40, beta.y).tap(); pause(1.2); menu("a second one there", has: ["Paste", "Select All"]); shot("w4-menu")
        take("Paste"); shot("w5-pasted"); stands("gammabeta", "what was copied comes back")
        twice(beta); shot("w6-word")
        // The round end of the second handle hangs below the word's end.
        let end = CGPoint(x: beta.x + 19, y: beta.y + 17)
        snap("w7-dragged", after: 1.4)
        screen(end.x, end.y).press(forDuration: 0.1, thenDragTo: screen(end.x + 45, end.y), withVelocity: 60, thenHoldForDuration: 1.6)
        pause(1); shot("w8-handle"); menu("a dragged handle", has: ["Cut", "Copy"])
        // A finger that is held beside the selection has the cursor come to it, and a tap there opens the menu.
        guard let alpha = place("alpha") else { say(false, "the first word"); return }
        snap("w9-held", after: 0.9)
        screen(alpha.x, alpha.y).press(forDuration: 1.6); pause(1); shot("w10-after"); menu("a held finger")
        screen(alpha.x, alpha.y).press(forDuration: 0.2); pause(1.2); menu("a tap at the cursor", has: ["Paste", "Select All"])
        take("Select All"); shot("w11-all")
    }
    /// A word that iOS would correct, and then two taps on another one before that is done.
    func test2Correction() {
        write("alpha beta gamma"); type(" teh"); shot("y0-typed")
        guard let beta = place("beta") else { say(false, "the words that were typed"); return }
        twice(beta); shot("y1-word"); menu("two taps beside a word that isn't finished", has: ["Cut", "Copy"])
        stands("alpha beta gamma", "the word that was tapped is as it was")
        type("x"); shot("y2-over"); stands("alpha x gamma", "what is typed takes the place of the word tapped")
    }
    /// A word that iOS has corrected, and a finger that slides down below the line that it was held in.
    func test5Drag() {
        write("hello"); type(" teh "); pause(1.5); shot("v0-corrected")
        guard let the = place("the") else { say(false, "teh is corrected"); return }
        screen(the.x + 7, the.y).tap(); pause(1.2); type("z"); shot("v1-tapped"); stands("thez", "a tap on the corrected word has the cursor go there")
        write("alpha beta gamma"); type("\nsecond line here\n"); shot("v2-lines")
        guard let beta = place("beta") else { say(false, "the first line"); return }
        snap("v3-down", after: 1.9)
        screen(beta.x, beta.y).press(forDuration: 0.9, thenDragTo: screen(beta.x, beta.y + 34), withVelocity: 60, thenHoldForDuration: 1.2)
        pause(1); type("x"); shot("v4-typed")
        say(place("beta") == nil, "what is typed goes into the word that the finger was held on"); stands("second line here", "the line below the finger is as it was")
    }
    /// What another app has copied, with its formatting and without, and a picture.
    func test3Formatted() {
        let html = "<p>Some <b>bold words</b>, <i>slanted ones</i> and <a href=\"https://example.com\">a link</a>.</p><ul><li>First point</li><li>Second point</li></ul>"
        let plain = "Some bold words, slanted ones and a link.\nFirst point\nSecond point"
        func copy() { UIPasteboard.general.setItems([["public.html": Data(html.utf8), "public.utf8-plain-text": plain]]) }
        copy(); write("")
        func ask() {
            guard let subject = place("Subject") else { say(false, "the composer's rows"); return }
            screen(size.width - 40, subject.y + 90).tap(); pause(1.2)
            if offered.isEmpty { screen(size.width - 40, subject.y + 90).tap(); pause(1.2) }
        }
        ask(); shot("z0-menu"); menu("formatted text to paste", has: ["Paste", "Paste and Match Style"])
        take("Paste"); shot("z1-formatted"); stands("bold words", "what is pasted")
        // With a word selected the menu is longer than the screen, and the button at its end opens all of it.
        if let word = place("slanted") {
            twice(word); shot("z4-long")
            if let last = app.menuItems.allElementsBoundByIndex.map({ $0.frame }).max(by: { $0.maxX < $1.maxX }) {
                screen(last.maxX + 18, last.midY).tap(); pause(1.2); shot("z5-list")
                note("the whole menu: \(offered), buttons \(app.buttons.allElementsBoundByIndex.map(\.label))")
                take("Paste and Match Style"); shot("z6-over"); say(place("slanted") == nil, "what is pasted takes the word's place")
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
}
