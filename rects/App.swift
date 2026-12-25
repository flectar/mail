// Asks UIKit for its edit menu at many rectangles, and notes where the menu lands. A probe only.
import UIKit

let out = ProcessInfo.processInfo.environment["OUT"] ?? NSTemporaryDirectory()
func say(_ s: String) {
    let line = s + "\n", path = out + "/log.txt"
    if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() }
    else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
}
func short(_ r: CGRect) -> String { "\(Int(r.minX)),\(Int(r.minY)) \(Int(r.width))x\(Int(r.height))" }

final class Host: UIView, UIEditMenuInteractionDelegate {
    lazy var menu = UIEditMenuInteraction(delegate: self)
    /// In the window.
    var target = CGRect.zero
    override init(frame: CGRect) { super.init(frame: frame); addInteraction(menu) }
    required init?(coder: NSCoder) { fatalError() }
    func present(_ rect: CGRect) {
        target = rect
        menu.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: convert(CGPoint(x: rect.midX, y: rect.midY), from: nil)))
    }
    func editMenuInteraction(_ i: UIEditMenuInteraction, menuFor c: UIEditMenuConfiguration, suggestedActions: [UIMenuElement]) -> UIMenu? {
        UIMenu(children: ["Cut", "Copy", "Paste", "Select All"].map { UIAction(title: $0) { _ in } })
    }
    func editMenuInteraction(_ i: UIEditMenuInteraction, targetRectFor c: UIEditMenuConfiguration) -> CGRect { convert(target, from: nil) }
}

final class Page: UIViewController {
    var cases: [(String, Host, CGRect)] = []
    let mark = UIView()
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        view.backgroundColor = .white
        let size = view.bounds.size, w = size.width
        let all = Host(frame: view.bounds), small = Host(frame: CGRect(x: 20, y: 202, width: w - 40, height: 84))
        small.layer.borderWidth = 0.5
        view.addSubview(all); view.addSubview(small)
        mark.backgroundColor = UIColor.systemBlue.withAlphaComponent(0.3); mark.isUserInteractionEnabled = false; view.addSubview(mark)
        say("the window is \(Int(w))x\(Int(size.height)), safe \(view.safeAreaInsets)")
        let xs: [(CGFloat, CGFloat)] = [(0, w), (0, w - 1), (1, w - 2), (4, w - 8), (8, w - 16), (16, w - 32), (20, w - 40), (40, w - 80), (0, 300), (0, 150), (w - 300, 300), (w - 150, 150), (-20, w + 40), (-20, w), (-1, w + 2), (150, 100)]
        for (name, host) in [("all", all), ("small", small)] {
            for y in [CGFloat(70), 200, 400] { for h in [CGFloat(20), 60, 200, 500] where y + h < size.height - 20 { for (x, width) in xs { cases.append((name, host, CGRect(x: x, y: y, width: width, height: h))) } } }
        }
        step(0)
    }
    func menus(_ v: UIView) -> [(String, CGRect)] {
        let name = String(describing: type(of: v))
        if name.contains("EditMenuListView") { return [(name, v.convert(v.bounds, to: nil))] }
        return v.subviews.flatMap { menus($0) }
    }
    func step(_ n: Int) {
        guard n < cases.count else { say("done"); return }
        let (name, host, rect) = cases[n]
        mark.frame = rect
        host.present(rect)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) {
            let windows = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.flatMap(\.windows)
            let found = windows.flatMap { self.menus($0) }
            if n == 0 && found.isEmpty { for w in windows { say(w.value(forKey: "recursiveDescription") as? String ?? "?") } }
            let menu = found.first?.1 ?? .zero
            let side = found.isEmpty ? "NONE" : menu.maxX < 60 || menu.minX > self.view.bounds.width - 60 ? "GONE" : menu.maxY <= rect.minY + 2 ? "above" : menu.minY >= rect.maxY - 2 ? "below" : "over"
            say("\(n) \(name) target \(short(rect)): \(side) \(found.map { short($0.1) }.joined(separator: " and "))")
            host.menu.dismissMenu()
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { self.step(n + 1) }
        }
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
