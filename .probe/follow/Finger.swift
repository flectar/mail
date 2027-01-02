// What a finger does on an iPad, where the mail list stands beside the open message.
import UIKit
import XCTest

/// A finger opens a message as it lifts, scrolls, selects by a hold and drags, as on a phone.
final class PadFingerTests: PadCase {
    /// Where a text stands in the list. It can also stand in the open message or among the folders.
    func row(_ text: String) -> CGPoint? { among(text, 244, 626) }
    func among(_ text: String, _ from: CGFloat, _ to: CGFloat) -> CGPoint? {
        for nth in 1...6 {
            guard let p = place(text, nth) else { return nil }
            if p.x > from && p.x < to { return p }
        }
        return nil
    }
    /// A swipe that rests first. The list takes a quicker one before its row hears of it.
    func slow(_ from: CGPoint, _ by: CGFloat) {
        screen(from.x, from.y).press(forDuration: 0.3, thenDragTo: screen(from.x, from.y + by), withVelocity: .slow, thenHoldForDuration: 0.3)
        pause(1.5)
    }
    func gone(_ text: String, _ what: String, in picture: String = "") { say(place(text, 1, in: picture) == nil, what) }

    func test1List() {
        start(look, "system"); let begun = see("f10-list")
        guard let first = row("Ana Ruiz") else { say(false, "the message to open"); return }
        touch(first.x, first.y); pause(2.5); let opened = see("f11-opened")
        other(messages(begun), messages(opened), "a tap opens the message beside the list", by: 0.01)
        guard let held = row("Design Digest") else { say(false, "the message to swipe over"); return }
        slow(held, -260); let swiped = see("f12-swiped")
        other(lists(opened), lists(swiped), "a slow swipe scrolls the list")
        same(messages(opened), messages(swiped), "and the same message stays open")
        slow(CGPoint(x: held.x, y: held.y - 200), 400); let back = see("f13-back")
        same(messages(opened), messages(back), "also on the way back")

        guard let rests = row("Design Digest") else { say(false, "the message to hold"); return }
        film("f20-holding") { screen(rests.x, rests.y).press(forDuration: 3.5) }
        pause(1.5); let picked = see("f21-held")
        gone("1 selected", "no toolbar comes while the finger rests", in: "f20-holding")
        stands("1 selected", "it is selected as the finger lifts")
        same(messages(opened), messages(picked), "and the same message stays open")
        guard let second = row("Rust Weekly") else { say(false, "a second message"); return }
        touch(second.x, second.y); pause(1.5); let two = see("f22-two")
        stands("2 selected", "a tap selects a second one")
        same(messages(opened), messages(two), "and opens nothing")
        touch(second.x, second.y); pause(1.5); shot("f23-one")
        stands("1 selected", "a tap takes it back")
        if let last = row("Design Digest") { touch(last.x, last.y); pause(1.5) }
        shot("f24-none"); gone("1 selected", "a tap takes the last one back")
        if let last = row("Design Digest") { touch(last.x, last.y); pause(2.5) }
        other(messages(opened), messages(see("f25-opened")), "then a tap opens again", by: 0.01)
    }
    func test2Message() {
        start(look, "long"); touch(list, 240); pause(3); let opened = see("f30-message")
        slow(CGPoint(x: message, y: 900), -350); let swiped = see("f31-swiped")
        other(messages(opened), messages(swiped), "a slow swipe scrolls the message", by: 0.01)
        gone("Copy", "and selects nothing")
        slow(CGPoint(x: message, y: 500), 350); shot("f32-back"); gone("Copy", "nor on the way back")
        guard let word = among("letter", 640, 1032) else { say(false, "a word to hold"); return }
        film("f33-holding") { screen(word.x, word.y).press(forDuration: 1.2) }
        pause(1); shot("f34-word"); stands("Copy", "a held word is selected and can be copied")
        touch(message, 1200); pause(1.5); shot("f35-away"); gone("Copy", "a tap beside it ends that")
    }
    /// A held message that moves goes alone. Once one is selected, all that are selected go along.
    func test3Drag() {
        start(look, "system"); pause(1); shot("f40-list")
        guard let one = row("Design Digest"), let folder = among("Archive", 0, 236) else { say(false, "a message and a folder"); return }
        func drop(_ name: String, _ from: CGPoint) {
            film(name) { screen(from.x, from.y).press(forDuration: 0.9, thenDragTo: screen(folder.x, folder.y), withVelocity: .slow, thenHoldForDuration: 1.5) }
            pause(1.5)
        }
        drop("f41-dragging", one); shot("f42-dropped")
        gone("1 selected", "nothing is selected on the way", in: "f41-dragging")
        gone("Invoice customer", "it lands in the folder")
        guard let first = row("Cloud Status") else { say(false, "another message"); return }
        hold(first.x, first.y, for: 0.9); shot("f43-one"); stands("1 selected", "the first one is selected as the finger lifts")
        guard let next = row("Partner meeting") else { say(false, "a further message"); return }
        film("f44-holding") { screen(next.x, next.y).press(forDuration: 3.5) }
        say(place("2 selected", 1, in: "f44-holding") != nil, "the further one is selected while the finger rests")
        pause(1); shot("f45-two"); stands("2 selected", "and stays selected after it")
        touch(next.x, next.y); pause(1.5); stands("1 selected", "a tap takes it back")
        drop("f46-both", next); shot("f47-dropped"); stands("2 conversations", "a drag that goes on from a hold takes both")
        gone("Notes contract", "the first one is gone from the list"); gone("Partner meeting", "the held one too")
    }
}
