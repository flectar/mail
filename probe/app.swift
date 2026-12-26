import UIKit
// Shows a menu or an alert after the app was told in one of several ways that it reads from right to left.
let args = CommandLine.arguments
let way = args.first { ["ltr", "scene", "semantic", "both", "language"].contains($0) } ?? "ltr"
let kind = args.first { ["menu", "alert", "three"].contains($0) } ?? "menu"
func symbol(_ n: String) -> UIImage? { UIImage(systemName: n) }
class Page: UIViewController {
    let button = UIButton(type: .system)
    override func viewDidLoad() {
        view.backgroundColor = .systemBackground
        button.setTitle("Menu", for: .normal)
        button.showsMenuAsPrimaryAction = true
        button.frame = CGRect(x: 150, y: 90, width: 100, height: 40)
        view.addSubview(button)
        let reply = UIAction(title: "رد", image: symbol("arrowshape.turn.up.backward")) { _ in }
        let all = UIAction(title: "Reply all", subtitle: "Everyone in it", image: symbol("arrowshape.turn.up.backward.2")) { _ in }
        let on = UIAction(title: "Checked", image: symbol("list.bullet"), state: .on) { _ in }
        let gone = UIAction(title: "Delete", image: symbol("trash"), attributes: .destructive) { _ in }
        let more = UIMenu(title: "More", image: symbol("folder"), children: [UIAction(title: "In it") { _ in }])
        let group = UIMenu(options: .displayInline, children: [UIAction(title: "In a group", image: symbol("calendar")) { _ in }, UIAction(title: "No picture") { _ in }])
        button.menu = UIMenu(title: "Message", children: [reply, all, on, gone, more, group])
    }
}
func dump(_ v: UIView, _ depth: Int = 0) {
    print("VIEW", String(repeating: " ", count: depth) + "\(type(of: v))", v.convert(v.bounds, to: nil), "rtl \(v.effectiveUserInterfaceLayoutDirection == .rightToLeft)", (v as? UILabel)?.text ?? "")
    for s in v.subviews { dump(s, depth + 1) }
}
class Scene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?; var over: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        let scene = scene as! UIWindowScene
        let page = Page()
        window = UIWindow(windowScene: scene); window!.rootViewController = page; window!.makeKeyAndVisible()
        // The app settles its direction once its window is there.
        if way == "scene" || way == "both" { scene.traitOverrides.layoutDirection = .rightToLeft }
        if way == "semantic" || way == "both" { UIView.appearance().semanticContentAttribute = .forceRightToLeft }
        print("the app goes from right to left: \(UIApplication.shared.userInterfaceLayoutDirection == .rightToLeft), iOS \(UIDevice.current.systemVersion)")
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) {
            if kind == "menu" { page.button.performPrimaryAction() } else {
                let w = UIWindow(windowScene: scene); w.rootViewController = UIViewController(); w.windowLevel = .alert; self.over = w
                let a = UIAlertController(title: "Delete this message?", message: "It goes to the trash. نعم أو لا.", preferredStyle: .alert)
                a.addAction(UIAlertAction(title: "Delete", style: .destructive))
                if kind == "three" { a.addAction(UIAlertAction(title: "Archive", style: .default)) }
                a.addAction(UIAlertAction(title: "Cancel", style: .cancel))
                w.makeKeyAndVisible(); w.rootViewController!.present(a, animated: true)
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.6) {
                for w in scene.windows { dump(w) }
                print("READY"); fflush(stdout)
            }
        }
    }
}
class App: UIResponder, UIApplicationDelegate {
    func application(_ a: UIApplication, configurationForConnecting s: UISceneSession, options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let c = UISceneConfiguration(name: nil, sessionRole: s.role); c.delegateClass = Scene.self; return c
    }
}
UIApplicationMain(CommandLine.argc, CommandLine.unsafeArgv, nil, NSStringFromClass(App.self))
