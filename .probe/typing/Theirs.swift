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
                guard ProcessInfo.processInfo.environment["OWN"] != nil, t.phase == .began else { continue }
                say("it really came \(Int(((t.timestamp - landed) * 1000).rounded())) ms after the one before")
                landed = t.timestamp
                typing_tell_recognizers(t) { say($0 ?? "") }
            }
            for t in event.allTouches ?? [] where moves && t.phase == .moved {
                let p = t.location(in: self)
                if abs(p.x - moved.x) + abs(p.y - moved.y) >= 1 { moved = p; say("a finger moves to \(Int(p.x.rounded())),\(Int(p.y.rounded()))") }
            }
        }
        super.sendEvent(event)
        beBusy(after: event)
    }
    /// What `be_busy_after` in native.m does.
    var busy: [String] = [], landed: TimeInterval = 0
    func beBusy(after event: UIEvent) {
        guard event.type == .touches else { return }
        for t in event.allTouches ?? [] where t.phase == .began || t.phase == .ended {
            let path = (ProcessInfo.processInfo.environment["OUT"] ?? NSTemporaryDirectory()) + "/busy.txt"
            if let all = try? String(contentsOfFile: path, encoding: .utf8), !all.isEmpty {
                try? FileManager.default.removeItem(atPath: path)
                busy = all.split(separator: " ").map(String.init)
            }
            if busy.isEmpty { return }
            let next = busy.removeFirst(), later = next.hasPrefix("w"), ms = Int(later ? String(next.dropFirst()) : next) ?? 0
            if ms == 0 { continue }
            func standStill() { Thread.sleep(forTimeInterval: Double(ms) / 1000); say("the app was busy for \(ms) ms") }
            if !later { standStill(); continue }
            let observer = CFRunLoopObserverCreateWithHandler(nil, CFRunLoopActivity.beforeWaiting.rawValue, false, .max) { _, _ in standStill() }
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
        }
    }
}

func titles(_ elements: [UIMenuElement]) -> String {
    elements.map { e in (e as? UIMenu).map { "\($0.title)(" + titles($0.children) + ")" } ?? "\"\(e.title)\"" }.joined(separator: " ")
}

class Page: UIViewController, UITextFieldDelegate, UITextViewDelegate {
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
        // The margin that apps have around a text.
        if ProcessInfo.processInfo.environment["INSET"] != nil {
            area.textContainerInset = UIEdgeInsets(top: 11, left: 18, bottom: 11, right: 18)
            area.textContainer.lineFragmentPadding = 0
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
    let tellsEnd = ProcessInfo.processInfo.environment["AWAY"] != nil
    func textFieldDidEndEditing(_ f: UITextField) { if tellsEnd { say("\(name(f)): gives the cursor up"); changed(f) } }
    func textViewDidEndEditing(_ t: UITextView) { if tellsEnd { say("\(name(t)): gives the cursor up"); changed(t) } }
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

/// Red counts the points up from the page's end, for a film.
final class Strip: UIView {
    override class var layerClass: AnyClass { CAGradientLayer.self }
}
/// The page "form" of our own test app with Apple's fields: it scrolls and ends above the keyboard. ROOM says how it
/// makes room: "guide" pins its end to the guide that follows the keyboard and leaves the rest to UIKit, "along" scrolls
/// to the field in the keyboard's own animation, and "after" has the page scroll there by itself.
final class FormPage: Page {
    let page = UIScrollView()
    let room: String = {
        let wanted = ProcessInfo.processInfo.environment["ROOM"] ?? ""
        return wanted.isEmpty ? "guide" : wanted
    }()
    var fields: [UITextField] = [], told = "", had: CGFloat = 0
    override func viewDidLoad() {
        view.backgroundColor = .systemBackground
        UIPasteboard.general.string = "copied"
        page.translatesAutoresizingMaskIntoConstraints = false
        page.contentInsetAdjustmentBehavior = .never
        view.addSubview(page)
        let asked = CACurrentMediaTime()
        view.keyboardLayoutGuide.usesBottomSafeArea = false
        let took = CACurrentMediaTime() - asked
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { say(String(format: "the keyboard's guide was there after %.2f ms", took * 1000)) }
        let end: NSLayoutYAxisAnchor = room == "guide" ? view.keyboardLayoutGuide.topAnchor : view.bottomAnchor
        page.topAnchor.constraint(equalTo: view.topAnchor).isActive = true
        page.leadingAnchor.constraint(equalTo: view.leadingAnchor).isActive = true
        page.trailingAnchor.constraint(equalTo: view.trailingAnchor).isActive = true
        page.bottomAnchor.constraint(equalTo: end).isActive = true
        let all: [(String, CGFloat)] = [("a", 130), ("b", 320), ("c", 470), ("d", 640), ("e", 760), ("f", 920), ("g", 1200)]
        for (name, y) in all {
            let f = UITextField(frame: CGRect(x: 20, y: y, width: view.bounds.width - 40, height: 22))
            f.text = "alpha beta gamma delta"; f.font = .systemFont(ofSize: 17); f.delegate = self; f.backgroundColor = .secondarySystemBackground
            names[ObjectIdentifier(f)] = name
            // An iPad's keyboard without the bar above it, as for a view that only takes keys.
            if ProcessInfo.processInfo.environment["PLAIN"] != nil {
                f.autocorrectionType = .no; f.spellCheckingType = .no
                f.inputAssistantItem.leadingBarButtonGroups = []; f.inputAssistantItem.trailingBarButtonGroups = []
            }
            page.addSubview(f); fields.append(f)
        }
        // A tap here takes the cursor away.
        let away = UIButton(type: .custom, primaryAction: UIAction { [weak self] _ in self?.view.endEditing(true) })
        away.frame = CGRect(x: 0, y: 40, width: view.bounds.width, height: 60); away.autoresizingMask = .flexibleWidth
        view.addSubview(away)
        if ProcessInfo.processInfo.environment["STRIP"] != nil {
            view.backgroundColor = UIColor(red: 0, green: 200 / 255, blue: 0, alpha: 1); page.backgroundColor = .white
            let strip = Strip(); strip.translatesAutoresizingMaskIntoConstraints = false; strip.isUserInteractionEnabled = false
            (strip.layer as! CAGradientLayer).colors = [UIColor(red: 1, green: 0, blue: 1, alpha: 1).cgColor, UIColor(red: 0, green: 0, blue: 1, alpha: 1).cgColor]
            view.addSubview(strip)
            strip.centerXAnchor.constraint(equalTo: view.centerXAnchor).isActive = true
            strip.widthAnchor.constraint(equalToConstant: 16).isActive = true
            strip.heightAnchor.constraint(equalToConstant: 255).isActive = true
            strip.bottomAnchor.constraint(equalTo: end).isActive = true
        }
        for name in [UIResponder.keyboardWillChangeFrameNotification, UIResponder.keyboardWillHideNotification] {
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: nil) { [weak self] note in self?.makeRoom(note) }
        }
        CADisplayLink(target: self, selector: #selector(eachFrame)).add(to: .main, forMode: .common)
    }
    func makeRoom(_ note: Notification) {
        guard room != "guide", let end = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return }
        var covered: CGFloat = 0
        if note.name != UIResponder.keyboardWillHideNotification {
            let inView: CGRect = view.convert(end, from: nil)
            covered = max(0, view.bounds.maxY - inView.minY)
        }
        let duration: Double = note.userInfo?[UIResponder.keyboardAnimationDurationUserInfoKey] as? Double ?? 0
        let curve: UInt = note.userInfo?[UIResponder.keyboardAnimationCurveUserInfoKey] as? UInt ?? 0
        let field: UITextField? = fields.first(where: { $0.isFirstResponder })
        let after: Bool = room == "after", page = self.page
        let change: () -> Void = {
            page.contentInset.bottom = covered
            guard let field = field, covered > 0 else { return }
            page.scrollRectToVisible(field.frame.insetBy(dx: 0, dy: -14), animated: after)
        }
        if after { return change() }
        UIView.animate(withDuration: duration, delay: 0, options: UIView.AnimationOptions(rawValue: curve << 16), animations: change)
    }
    @objc func eachFrame() {
        let shown: CALayer = page.layer.presentation() ?? page.layer
        let at: CGFloat = -shown.bounds.origin.y, height: CGFloat = shown.bounds.height - page.contentInset.bottom
        let line = String(format: "PAGE at %.1f, room %.1f", Double(at), Double(height))
        if line != told { told = line; say(line) }
    }
    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        page.contentSize = CGSize(width: view.bounds.width, height: 1700)
        for f in fields { f.frame.size.width = view.bounds.width - 40 }
        // Here it moves along with the keyboard.
        if room == "guide", page.bounds.height < had, let field = fields.first(where: { $0.isFirstResponder }) {
            page.scrollRectToVisible(field.frame.insetBy(dx: 0, dy: -14), animated: false)
        }
        had = page.bounds.height
    }
    override func viewDidAppear(_ animated: Bool) {
        // The tests wait for this file.
        let out = (ProcessInfo.processInfo.environment["OUT"] ?? NSTemporaryDirectory())
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { try? "ready".write(toFile: out + "/places-shown.txt", atomically: true, encoding: .utf8) }
    }
}

@main final class Main: UIResponder, UIApplicationDelegate {
    var window: UIWindow?
    func application(_ a: UIApplication, didFinishLaunchingWithOptions o: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        views_beat((ProcessInfo.processInfo.environment["OUT"] ?? NSTemporaryDirectory()) + "/beat")
        if ProcessInfo.processInfo.environment["ASKS"] != nil { views_scenes { say($0 ?? "") } }
        if ProcessInfo.processInfo.environment["CHOICE"] != nil { views_watch { say($0 ?? "") } }
        if isForm { views_keyboard { say($0 ?? "") }; views_frames { say($0 ?? "") } }
        if isForm && moves { views_follow { say($0 ?? "") } }
        // An app without scenes, as the real one is, which Xcode 26 still allows.
        if Bundle.main.object(forInfoDictionaryKey: "UIApplicationSceneManifest") == nil {
            let w = Window(frame: UIScreen.main.bounds); w.rootViewController = isForm ? FormPage() : Page(); w.makeKeyAndVisible(); window = w
        }
        return true
    }
    func application(_ a: UIApplication, configurationForConnecting s: UISceneSession, options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let c = UISceneConfiguration(name: nil, sessionRole: s.role); c.delegateClass = Scene.self; return c
    }
}
let isForm = ProcessInfo.processInfo.environment["PAGE"] == "form"
final class Scene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let w = Window(windowScene: scene); w.rootViewController = isForm ? FormPage() : Page(); w.makeKeyAndVisible(); window = w
    }
}
