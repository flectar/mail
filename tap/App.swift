// Which of several scroll views without any height a tap on the status bar asks for. A probe only.
import UIKit

func say(_ s: String) {
    let line = s + "\n", path = (ProcessInfo.processInfo.environment["OUT"] ?? NSTemporaryDirectory()) + "/log.txt"
    if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); try? h.close() }
    else { try? line.write(toFile: path, atomically: false, encoding: .utf8) }
}

final class Page: UIViewController, UIScrollViewDelegate {
    var bars: [UIScrollView] = []
    let parts: Int = Int(ProcessInfo.processInfo.environment["PARTS"] ?? "1") ?? 1
    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
        for n in 0..<parts {
            let bar = UIScrollView(frame: .zero)
            bar.contentSize = CGSize(width: 2, height: 2)
            bar.contentOffset = CGPoint(x: 0, y: 2)
            bar.delegate = self
            bar.tag = n
#if compiler(>=6.2)
            if #available(iOS 26, *) { bar.topEdgeEffect.isHidden = true; bar.bottomEdgeEffect.isHidden = true; bar.leftEdgeEffect.isHidden = true; bar.rightEdgeEffect.isHidden = true }
#endif
            view.addSubview(bar); bars.append(bar)
        }
    }
    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        let one = view.bounds.width / CGFloat(parts)
        for (n, bar) in bars.enumerated() { bar.frame = CGRect(x: CGFloat(n) * one, y: 0, width: one, height: 0) }
        say("  page \(view.bounds.size), safe area \(view.safeAreaInsets)")
    }
    func scrollViewShouldScrollToTop(_ s: UIScrollView) -> Bool { say("  asked part \(s.tag) of \(parts), which is at \(Int(s.frame.minX)) to \(Int(s.frame.maxX)), offset \(s.contentOffset.y)"); return false }
    func scrollViewDidScroll(_ s: UIScrollView) { say("  part \(s.tag) scrolled to \(s.contentOffset)") }
}

@main final class Main: UIResponder, UIApplicationDelegate {
    var window: UIWindow?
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
