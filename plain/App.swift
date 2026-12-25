// A view that draws its own text and takes all touches, as winit's does, and over it one that only speaks with UIKit: how the
// edit menu, the handles and the loupe do with such a pair. A probe only.
import UIKit

let env = ProcessInfo.processInfo.environment
var last = Date()
func say(_ s: String) {
    let since = Int(Date().timeIntervalSince(last) * 1000)
    let line = "  \(String(repeating: " ", count: max(0, 5 - "\(since)".count)))\(since) ms  \(s)\n"
    let path = (env["OUT"] ?? NSTemporaryDirectory()) + "/log.txt"
    if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() }
    else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
}
func titles(_ elements: [UIMenuElement]) -> String {
    elements.map { e in (e as? UIMenu).map { "\($0.title)(" + titles($0.children) + ")" } ?? "\"\(e.title)\"" }.joined(separator: " ")
}

/// Letters of one width in lines of 24, from (20, 150) on.
let letter: CGFloat = 14, line: CGFloat = 30, row = 24
let font = UIFont.monospacedSystemFont(ofSize: letter / ("m" as NSString).size(withAttributes: [.font: UIFont.monospacedSystemFont(ofSize: 100, weight: .regular)]).width * 100, weight: .regular)
var written = "alpha beta gamma delta  one two three four five six seven eight nine ten    "
var cursor = 0, anchor = 0
func caret(_ at: Int) -> CGRect { CGRect(x: 20 + CGFloat(at % row) * letter, y: 150 + CGFloat(at / row) * line, width: 2, height: line - 6) }
func place(_ p: CGPoint) -> Int { min(written.count, max(0, Int((p.y - 150 + 3) / line)) * row + min(row - 1, max(0, Int(((p.x - 20) / letter).rounded())))) }

final class Position: UITextPosition { let at: Int; init(_ at: Int) { self.at = at } }
final class Range_: UITextRange {
    let a: Int, b: Int
    init(_ a: Int, _ b: Int) { self.a = min(a, b); self.b = max(a, b) }
    override var start: UITextPosition { Position(a) }
    override var end: UITextPosition { Position(b) }
    override var isEmpty: Bool { a == b }
}
final class Rect_: UITextSelectionRect {
    let r: CGRect, first: Bool, lastOne: Bool
    init(_ r: CGRect, _ first: Bool, _ last: Bool) { self.r = r; self.first = first; lastOne = last }
    override var rect: CGRect { r }
    override var writingDirection: NSWritingDirection { .leftToRight }
    override var containsStart: Bool { first }
    override var containsEnd: Bool { lastOne }
    override var isVertical: Bool { false }
}

/// Over the other one, draws nothing.
final class Speaker: UIView, UITextInput, UIEditMenuInteractionDelegate, UITextSelectionDisplayInteractionDelegate {
    var inside = false
    var menu: UIEditMenuInteraction!, shows: UITextSelectionDisplayInteraction?
    var isOpen = false, wentAt = Date.distantPast
    override var canBecomeFirstResponder: Bool { true }
    override func point(inside p: CGPoint, with event: UIEvent?) -> Bool {
        if inside || event == nil { say("asked whether \(Int(p.x)),\(Int(p.y)) is inside, event \(event.map { "\($0.type.rawValue)" } ?? "none"): \(inside)") }
        return inside
    }
    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        let some = cursor != anchor
        switch action {
        case #selector(copy(_:)), #selector(cut(_:)): return some
        case #selector(paste(_:)): return UIPasteboard.general.hasStrings
        case #selector(pasteAndMatchStyle(_:)): say("asked for pasteAndMatchStyle:"); return UIPasteboard.general.hasStrings
        case #selector(select(_:)): return !some
        case #selector(selectAll(_:)): return abs(cursor - anchor) < written.count
        default:
            let s = super.canPerformAction(action, withSender: sender)
            if s { say("UIKit has \(action) too") }
            return s
        }
    }
    override func copy(_ s: Any?) { say("copy:") }
    override func cut(_ s: Any?) { say("cut:") }
    override func paste(_ s: Any?) { let t = Date(); let what = UIPasteboard.general.string; say("paste: \(what ?? "nothing") in \(Int(Date().timeIntervalSince(t) * 1000)) ms") }
    override func select(_ s: Any?) { say("select:"); anchor = 6; cursor = 10; changed(); present("from its own action") }
    override func selectAll(_ s: Any?) { say("selectAll:"); anchor = 0; cursor = written.count; changed(); present("from its own action") }
    func changed() { inputDelegate?.selectionWillChange(self); inputDelegate?.selectionDidChange(self); shows?.setNeedsSelectionUpdate(); superview?.setNeedsDisplay() }
    func present(_ why: String) {
        inside = env["INSIDE"] == "1"
        let r = caret(max(cursor, anchor))
        say("presents the menu \(why)")
        menu.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: CGPoint(x: r.midX, y: r.midY)))
    }
    func editMenuInteraction(_ i: UIEditMenuInteraction, menuFor c: UIEditMenuConfiguration, suggestedActions: [UIMenuElement]) -> UIMenu? {
        say("a menu for \(cursor),\(anchor): \(titles(suggestedActions))"); if env["INSIDE"] == "1" { inside = false }
        guard let plain = env["PLAIN"] else { return nil }
        let words = "Our own words"
        let one: UIMenuElement
        switch plain {
        case "command": one = UICommand(title: words, action: #selector(pasteAndMatchStyle(_:)))
        case "command-empty": one = UICommand(title: "", action: #selector(pasteAndMatchStyle(_:)))
        case "action": one = UIAction(title: words, identifier: .pasteAndMatchStyle) { [self] _ in read("the action") }
        case "action-empty": one = UIAction(title: "", identifier: .pasteAndMatchStyle) { [self] _ in read("the action") }
        default: one = UIAction(title: words) { [self] _ in read("an action of our own") }
        }
        for e in suggestedActions {
            say("    \(type(of: e)) \((e as? UIMenu)?.identifier.rawValue ?? "")")
            for c in (e as? UIMenu)?.children ?? [] { say("        \(type(of: c)) \"\(c.title)\" \((c as? UICommand).map { "\($0.action)" } ?? "") \((c as? UIAction)?.identifier.rawValue ?? "")") }
        }
        return UIMenu(children: suggestedActions.map { e in
            guard let m = e as? UIMenu, let n = m.children.firstIndex(where: { ($0 as? UICommand)?.action == #selector(paste(_:)) }) else { return e }
            var all = m.children; all.insert(one, at: n + 1)
            return m.replacingChildren(all)
        })
    }
    func read(_ by: String) { let t = Date(); let what = UIPasteboard.general.string; say("\(by) reads \(what ?? "nothing") in \(Int(Date().timeIntervalSince(t) * 1000)) ms") }
    override func pasteAndMatchStyle(_ s: Any?) { read("pasteAndMatchStyle:, sent by a \(s.map { "\(type(of: $0))" } ?? "nothing"),") }
    func editMenuInteraction(_ i: UIEditMenuInteraction, targetRectFor c: UIEditMenuConfiguration) -> CGRect {
        let a = caret(min(cursor, anchor)), b = caret(max(cursor, anchor))
        return a.minY == b.minY ? a.union(b) : CGRect(x: 20, y: a.minY, width: CGFloat(row) * letter, height: b.maxY - a.minY)
    }
    func editMenuInteraction(_ i: UIEditMenuInteraction, willPresentMenuFor c: UIEditMenuConfiguration, animator: any UIEditMenuInteractionAnimating) { isOpen = true; say("THE MENU COMES"); animator.addCompletion { say("the menu is there") } }
    func editMenuInteraction(_ i: UIEditMenuInteraction, willDismissMenuFor c: UIEditMenuConfiguration, animator: any UIEditMenuInteractionAnimating) { isOpen = false; wentAt = Date(); say("THE MENU GOES"); animator.addCompletion { say("the menu is gone") } }

    // UITextInput
    var hasText: Bool { true }
    func insertText(_ t: String) { say("types \(t)") }
    func deleteBackward() { say("deletes") }
    func text(in r: UITextRange) -> String? { let r = r as! Range_; return (written as NSString).substring(with: NSRange(location: r.a, length: r.b - r.a)) }
    func replace(_ r: UITextRange, withText t: String) {}
    var selectedTextRange: UITextRange? { get { Range_(cursor, anchor) } set { if let r = newValue as? Range_ { say("UIKit selects \(r.a) to \(r.b)"); anchor = r.a; cursor = r.b; superview?.setNeedsDisplay() } } }
    var markedTextRange: UITextRange? { nil }
    var markedTextStyle: [NSAttributedString.Key: Any]?
    func setMarkedText(_ t: String?, selectedRange: NSRange) {}
    func unmarkText() {}
    var beginningOfDocument: UITextPosition { Position(0) }
    var endOfDocument: UITextPosition { Position(written.count) }
    func textRange(from a: UITextPosition, to b: UITextPosition) -> UITextRange? { Range_((a as! Position).at, (b as! Position).at) }
    func position(from p: UITextPosition, offset: Int) -> UITextPosition? { let to = (p as! Position).at + offset; return to < 0 || to > written.count ? nil : Position(to) }
    func position(from p: UITextPosition, in d: UITextLayoutDirection, offset: Int) -> UITextPosition? { position(from: p, offset: d == .left ? -offset : d == .right ? offset : d == .up ? -offset * row : offset * row) }
    func compare(_ a: UITextPosition, to b: UITextPosition) -> ComparisonResult { let x = (a as! Position).at, y = (b as! Position).at; return x < y ? .orderedAscending : x == y ? .orderedSame : .orderedDescending }
    func offset(from a: UITextPosition, to b: UITextPosition) -> Int { (b as! Position).at - (a as! Position).at }
    weak var inputDelegate: (any UITextInputDelegate)?
    lazy var tokenizer: any UITextInputTokenizer = UITextInputStringTokenizer(textInput: self)
    func position(within r: UITextRange, farthestIn d: UITextLayoutDirection) -> UITextPosition? { d == .left || d == .up ? r.start : r.end }
    func characterRange(byExtending p: UITextPosition, in d: UITextLayoutDirection) -> UITextRange? { let at = (p as! Position).at; return Range_(at, min(written.count, at + 1)) }
    func baseWritingDirection(for p: UITextPosition, in d: UITextStorageDirection) -> NSWritingDirection { .leftToRight }
    func setBaseWritingDirection(_ w: NSWritingDirection, for r: UITextRange) {}
    func firstRect(for r: UITextRange) -> CGRect { caret((r as! Range_).a) }
    func caretRect(for p: UITextPosition) -> CGRect { caret((p as! Position).at) }
    func selectionRects(for range: UITextRange) -> [UITextSelectionRect] {
        let r = range as! Range_
        if r.a == r.b { return [] }
        let first = r.a / row, lastRow = (r.b - 1) / row
        return (first...lastRow).map { n in
            let from = max(r.a, n * row), to = min(r.b, (n + 1) * row)
            let c = caret(from)
            return Rect_(CGRect(x: c.minX, y: c.minY, width: CGFloat(to - from) * letter, height: c.height), n == first, n == lastRow)
        }
    }
    func closestPosition(to p: CGPoint) -> UITextPosition? { Position(place(p)) }
    func closestPosition(to p: CGPoint, within r: UITextRange) -> UITextPosition? { Position(min((r as! Range_).b, max((r as! Range_).a, place(p)))) }
    func characterRange(at p: CGPoint) -> UITextRange? { let at = place(p); return Range_(at, min(written.count, at + 1)) }
}

/// Takes the touches and draws.
final class Back: UIView {
    let speaker = Speaker()
    var from = CGPoint.zero, wasOpen = false, hold: Timer?, loupe: UITextLoupeSession?
    var before = (0, 0)
    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .systemBackground
        speaker.frame = bounds; speaker.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        addSubview(speaker)
        speaker.menu = UIEditMenuInteraction(delegate: speaker)
        speaker.addInteraction(speaker.menu)
        if env["HANDLES"] == "1" {
            let shows = UITextSelectionDisplayInteraction(textInput: speaker, delegate: speaker)
            speaker.addInteraction(shows); speaker.shows = shows
            shows.isActivated = true
            if env["BARE"] == "1" { shows.cursorView.alpha = 0; shows.highlightView.alpha = 0 }
        }
    }
    required init?(coder: NSCoder) { fatalError() }
    override func draw(_ r: CGRect) {
        let c = UIGraphicsGetCurrentContext()!
        c.setFillColor(UIColor.systemYellow.cgColor)
        for s in speaker.selectionRects(for: Range_(cursor, anchor)) { c.fill(s.rect) }
        for n in 0...(written.count / row) {
            let t = String(written.dropFirst(n * row).prefix(row))
            (t as NSString).draw(at: CGPoint(x: 20, y: caret(n * row).minY), withAttributes: [.font: font, .foregroundColor: UIColor.label])
        }
        c.setFillColor(UIColor.systemRed.cgColor)
        if cursor == anchor { c.fill(caret(cursor)) }
    }
    override func touchesBegan(_ ts: Set<UITouch>, with e: UIEvent?) {
        let p = ts.first!.location(in: self)
        last = Date()
        say("the back view gets a finger at \(Int(p.x)),\(Int(p.y)), menu open: \(speaker.isOpen), went \(Int(Date().timeIntervalSince(speaker.wentAt) * 1000)) ms ago")
        from = p; wasOpen = speaker.isOpen || Date().timeIntervalSince(speaker.wentAt) < 0.1; before = (cursor, anchor)
        hold = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: false) { [self] _ in
            say("it is held"); cursor = place(from); anchor = cursor; speaker.changed()
            if env["LOUPE"] != nil {
                let widget: UIView? = env["LOUPE"] == "cursor" ? speaker.shows?.cursorView : nil
                loupe = UITextLoupeSession.begin(at: from, fromSelectionWidgetView: widget, in: self)
                say("a loupe: \(loupe != nil)")
            }
        }
    }
    override func touchesMoved(_ ts: Set<UITouch>, with e: UIEvent?) {
        let p = ts.first!.location(in: self)
        if hypot(p.x - from.x, p.y - from.y) > 10, hold?.isValid == true { hold?.invalidate(); say("the finger moves on"); if env["CLOSE"] == "1" { speaker.menu.dismissMenu() } }
        if let loupe { cursor = place(p); anchor = cursor; speaker.changed(); loupe.move(to: p, withCaretRect: caret(cursor), trackingCaret: true) }
    }
    override func touchesEnded(_ ts: Set<UITouch>, with e: UIEvent?) {
        let p = ts.first!.location(in: self)
        let taps = hold?.isValid == true; hold?.invalidate()
        loupe?.invalidate(); loupe = nil
        say("it lifts, menu open: \(speaker.isOpen)")
        if !taps { return }
        if !speaker.isFirstResponder { say("first responder: \(speaker.becomeFirstResponder())") }
        let at = place(p)
        if before.0 != before.1, at >= min(before.0, before.1), at <= max(before.0, before.1) { }
        else { cursor = at; anchor = at; speaker.changed() }
        if (cursor, anchor) == before {
            if wasOpen { say("closes it"); speaker.menu.dismissMenu() } else { DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { self.speaker.present("after a tap") } }
        } else if speaker.isOpen { say("hides it"); speaker.menu.dismissMenu() }
    }
    override func touchesCancelled(_ ts: Set<UITouch>, with e: UIEvent?) { hold?.invalidate(); loupe?.invalidate(); loupe = nil; say("the finger is taken away") }
}

final class Page: UIViewController {
    override func loadView() { view = Back(frame: UIScreen.main.bounds) }
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        let v = (view as! Back).speaker
        let look = UIButton(type: .system, primaryAction: UIAction(title: "Look") { _ in
            if let s = v.shows {
                say("cursor view \(type(of: s.cursorView)) \(s.cursorView.frame) in \(s.cursorView.superview.map { "\(type(of: $0))" } ?? "nothing"), highlight \(type(of: s.highlightView)) \(s.highlightView.frame)")
                for h in s.handleViews { say("handle \(type(of: h)) \(h.convert(h.bounds, to: v)) hidden \(h.isHidden) in \(h.superview.map { "\(type(of: $0))" } ?? "nothing")") }
            }
            say("views over the text: \(v.subviews.map { "\(type(of: $0))" })")
        })
        look.frame = CGRect(x: 20, y: 80, width: 80, height: 44); view.addSubview(look)
        let words = UIButton(type: .system, primaryAction: UIAction(title: "Words") { _ in anchor = 6; cursor = 16; v.changed() })
        words.frame = CGRect(x: 110, y: 80, width: 80, height: 44); view.addSubview(words)
        let lines = UIButton(type: .system, primaryAction: UIAction(title: "Lines") { _ in anchor = 11; cursor = 58; v.changed() })
        lines.frame = CGRect(x: 200, y: 80, width: 80, height: 44); view.addSubview(lines)
        let read = UIButton(type: .system, primaryAction: UIAction(title: "Read") { _ in let t = Date(); say("reads \(UIPasteboard.general.string ?? "nothing") in \(Int(Date().timeIntervalSince(t) * 1000)) ms") })
        read.frame = CGRect(x: 290, y: 80, width: 80, height: 44); view.addSubview(read)
    }
}

@main final class Main: UIResponder, UIApplicationDelegate {
    func application(_ a: UIApplication, didFinishLaunchingWithOptions o: [UIApplication.LaunchOptionsKey: Any]?) -> Bool { true }
    func application(_ a: UIApplication, configurationForConnecting s: UISceneSession, options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let c = UISceneConfiguration(name: nil, sessionRole: s.role); c.delegateClass = Scene.self; return c
    }
}
final class Scene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let w = UIWindow(windowScene: scene); w.rootViewController = Page(); w.makeKeyAndVisible(); window = w
    }
}
