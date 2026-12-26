// What UIKit's own text fields do with taps and held fingers: when their menu comes and goes, and where the cursor
// stands then. A probe only.
import UIKit

var last = Date()
func say(_ s: String) {
    let since = Int(Date().timeIntervalSince(last) * 1000)
    let line = "  \(String(repeating: " ", count: max(0, 5 - "\(since)".count)))\(since) ms  \(s)\n"
    let path = (ProcessInfo.processInfo.environment["OUT"] ?? NSTemporaryDirectory()) + "/log.txt"
    if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() }
    else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
}

/// With MOVES the log also says where a finger goes, what is selected meanwhile, and where the handles stand.
let moves = ProcessInfo.processInfo.environment["MOVES"] != nil
/// Every finger that comes and goes. The times in the log count from the last one.
final class Window: UIWindow {
    var moved = CGPoint.zero
    override func sendEvent(_ event: UIEvent) {
        if event.type == .touches {
            for t in event.allTouches ?? [] where t.phase == .began || t.phase == .ended || t.phase == .cancelled {
                let p = t.location(in: self)
                last = Date()
                say("a finger \(t.phase == .began ? "comes down" : t.phase == .ended ? "lifts" : "is taken away") at \(Int(p.x)),\(Int(p.y)), tap \(t.tapCount)")
            }
            for t in event.allTouches ?? [] where moves && t.phase == .moved {
                let p = t.location(in: self)
                if abs(p.x - moved.x) + abs(p.y - moved.y) >= 1 { moved = p; say("a finger moves to \(Int(p.x.rounded())),\(Int(p.y.rounded()))") }
            }
        }
        super.sendEvent(event)
    }
}

func titles(_ elements: [UIMenuElement]) -> String {
    elements.map { e in (e as? UIMenu).map { "\($0.title)(" + titles($0.children) + ")" } ?? "\"\(e.title)\"" }.joined(separator: " ")
}

final class Page: UIViewController, UITextFieldDelegate, UITextViewDelegate {
    let empty = UITextField(), line = UITextField(), secret = UITextField(), area = UITextView(), long = UITextView(), shown = UITextView()
    var names: [ObjectIdentifier: String] = [:]
    func name(_ v: UIView) -> String { names[ObjectIdentifier(v)] ?? "?" }
    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
        let paste = ProcessInfo.processInfo.environment["PASTE"] != "0"
        if paste { UIPasteboard.general.string = "copied" } else { UIPasteboard.general.items = [] }
        if ProcessInfo.processInfo.environment["RICH"] != nil {
            area.allowsEditingTextAttributes = true
            UIPasteboard.general.setObjects([NSAttributedString(string: "copied", attributes: [.font: UIFont.boldSystemFont(ofSize: 17)])])
        }
        line.text = "alpha beta gamma delta"
        secret.text = "sesame"; secret.isSecureTextEntry = true
        area.text = "one two three\nfour five six\nseven eight nine"
        if let text = ProcessInfo.processInfo.environment["TEXT"] { area.text = text }
        long.text = (1...40).map { "line \($0) of a long text" }.joined(separator: "\n")
        shown.text = "only to be read"; shown.isEditable = false
        let w = view.bounds.width - 40
        for (v, n, y, h) in [(empty as UIView, "empty", 70, 36), (line, "line", 114, 36), (secret, "secret", 158, 36), (area, "area", 202, 84), (long, "long", 294, 110), (shown, "shown", 412, 36)] {
            v.frame = CGRect(x: 20, y: CGFloat(y), width: w, height: CGFloat(h))
            v.accessibilityIdentifier = n
            names[ObjectIdentifier(v)] = n
            if let f = v as? UITextField { f.borderStyle = .roundedRect; f.delegate = self; f.font = .systemFont(ofSize: 17); f.addTarget(self, action: #selector(typed), for: .editingChanged) }
            if let t = v as? UITextView { t.layer.borderWidth = 1; t.layer.borderColor = UIColor.separator.cgColor; t.delegate = self; t.font = .systemFont(ofSize: 17) }
            view.addSubview(v)
        }
        // Room for a finger that goes far up and down, without the text scrolling by itself.
        if ProcessInfo.processInfo.environment["TALL"] != nil { long.frame.size.height = 200; shown.isHidden = true }
        if moves {
            RunLoop.main.add(Timer(timeInterval: 1.0 / 60, repeats: true) { [weak self] _ in self?.look() }, forMode: .common)
            views_follow { say($0 ?? "") }
        }
        if let order = ProcessInfo.processInfo.environment["GLASS"] { views_glass(order) { say($0 ?? "") } }
    }
    var known = ""
    /// While a handle is dragged the delegate hears nothing.
    func look() {
        for v in [line, area, long] as [UIView & UITextInput] where v.isFirstResponder {
            if let r = v.selectedTextRange, known != "\(name(v)) \(v.offset(from: v.beginningOfDocument, to: r.start)) \(v.offset(from: v.beginningOfDocument, to: r.end))" { changed(v) }
        }
    }
    /// Where the cursor would be at each place of a text, in the window, for the tests to hit a letter.
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        let out = (ProcessInfo.processInfo.environment["OUT"] ?? NSTemporaryDirectory())
        for v in [line, secret, area, long, shown] as [UIView & UITextInput] {
            let count = v.offset(from: v.beginningOfDocument, to: v.endOfDocument)
            let places = (0...min(count, 240)).map { at -> String in
                let r = (v.textInputView ?? v).convert(v.caretRect(for: v.position(from: v.beginningOfDocument, offset: at)!), to: nil)
                return "\(r.midX) \(r.midY)"
            }
            try? places.joined(separator: "\n").write(toFile: out + "/places-\(name(v)).txt", atomically: true, encoding: .utf8)
        }
    }
    func changed(_ v: UIView & UITextInput) {
        guard let r = v.selectedTextRange else { say("\(name(v)): nothing selected"); return }
        let a = v.offset(from: v.beginningOfDocument, to: r.start), b = v.offset(from: v.beginningOfDocument, to: r.end)
        known = "\(name(v)) \(a) \(b)"
        say("\(name(v)): " + (a == b ? "cursor at \(a)" : "selects \(a) to \(b) \"\(v.text(in: r) ?? "")\""))
    }
    func other(_ v: UIView, _ text: String?) { say("\(name(v)) now has \"\((text ?? "").replacingOccurrences(of: "\n", with: "/").prefix(90))\"") }
    @objc func typed(_ f: UITextField) { other(f, f.text) }
    func textViewDidChange(_ t: UITextView) { other(t, t.text) }
    func textFieldDidChangeSelection(_ f: UITextField) { changed(f) }
    func textViewDidChangeSelection(_ t: UITextView) { changed(t) }
    func textFieldDidBeginEditing(_ f: UITextField) { say("\(name(f)): has the cursor"); listen(f) }
    func textViewDidBeginEditing(_ t: UITextView) { say("\(name(t)): has the cursor"); listen(t) }
    var listens = false
    /// What the field tells the keyboard about its changes.
    func listen(_ v: UITextInput) {
        if listens || ProcessInfo.processInfo.environment["CHOICE"] == nil { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
            guard let delegate = v.inputDelegate else { return say("NO delegate of the keyboard") }
            if !self.listens { self.listens = true; views_listen(delegate) { say($0 ?? "") } }
        }
    }
    func scrollViewWillBeginDragging(_ s: UIScrollView) { say("\(name(s)): scrolls from \(Int(s.contentOffset.y))") }
    func scrollViewDidEndDragging(_ s: UIScrollView, willDecelerate d: Bool) { say("\(name(s)): let go at \(Int(s.contentOffset.y)), glides \(d)") }
    func scrollViewDidEndDecelerating(_ s: UIScrollView) { say("\(name(s)): rests at \(Int(s.contentOffset.y))") }
    func textField(_ f: UITextField, editMenuForCharactersIn range: NSRange, suggestedActions: [UIMenuElement]) -> UIMenu? { say("\(name(f)): a menu for \(range.location)+\(range.length): \(titles(suggestedActions))"); return nil }
    func textView(_ t: UITextView, editMenuForTextIn range: NSRange, suggestedActions: [UIMenuElement]) -> UIMenu? { say("\(name(t)): a menu for \(range.location)+\(range.length): \(titles(suggestedActions))"); return nil }
    func textField(_ f: UITextField, willPresentEditMenuWith animator: any UIEditMenuInteractionAnimating) { say("\(name(f)): THE MENU COMES") }
    func textField(_ f: UITextField, willDismissEditMenuWith animator: any UIEditMenuInteractionAnimating) { say("\(name(f)): THE MENU GOES") }
    func textView(_ t: UITextView, willPresentEditMenuWith animator: any UIEditMenuInteractionAnimating) { say("\(name(t)): THE MENU COMES") }
    func textView(_ t: UITextView, willDismissEditMenuWith animator: any UIEditMenuInteractionAnimating) { say("\(name(t)): THE MENU GOES") }
}

@main final class Main: UIResponder, UIApplicationDelegate {
    var window: UIWindow?
    func application(_ a: UIApplication, didFinishLaunchingWithOptions o: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        views_beat((ProcessInfo.processInfo.environment["OUT"] ?? NSTemporaryDirectory()) + "/beat")
        if ProcessInfo.processInfo.environment["CHOICE"] != nil { views_watch { say($0 ?? "") } }
        return true
    }
    func application(_ a: UIApplication, configurationForConnecting s: UISceneSession, options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let c = UISceneConfiguration(name: nil, sessionRole: s.role); c.delegateClass = Scene.self; return c
    }
}
final class Scene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let w = Window(windowScene: scene); w.rootViewController = Page(); w.makeKeyAndVisible(); window = w
    }
}
