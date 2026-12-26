import UIKit
// Opens a menu with each way to turn a symbol around, in a scene that goes one way or the other,
// and prints how an image view shows the same images.
let rtl = CommandLine.arguments.contains("rtl")
let names = ["arrowshape.turn.up.left", "arrowshape.turn.up.backward", "arrowshape.turn.up.backward.2", "arrowshape.turn.up.forward",
             "chevron.backward", "sidebar.leading", "arrow.uturn.backward", "list.bullet", "text.quote", "calendar"]
// A name with a side and the one with a direction: from left to right both should show the same drawing.
let pairs = [("arrow.left", "arrow.backward"), ("chevron.left", "chevron.backward"), ("chevron.right", "chevron.forward"),
             ("arrowshape.turn.up.left", "arrowshape.turn.up.backward"), ("arrowshape.turn.up.left.2", "arrowshape.turn.up.backward.2"),
             ("arrowshape.turn.up.right", "arrowshape.turn.up.forward"), ("sidebar.left", "sidebar.leading")]
func drawn(_ name: String, _ way: UITraitEnvironmentLayoutDirection, _ points: CGFloat, _ n: Int) -> [UInt8] {
    let traits = UITraitCollection { $0.layoutDirection = way; $0.displayScale = 1; $0.userInterfaceStyle = .light }
    let i = UIImage(systemName: name, withConfiguration: UIImage.SymbolConfiguration(pointSize: points, weight: .regular, scale: .medium).withTraitCollection(traits))!
    let f = UIGraphicsImageRendererFormat(); f.scale = 1; f.opaque = false
    let c = UIGraphicsImageRenderer(size: CGSize(width: n, height: n), format: f).image { _ in
        i.draw(in: CGRect(x: (CGFloat(n) - i.size.width) / 2, y: (CGFloat(n) - i.size.height) / 2, width: i.size.width, height: i.size.height)) }.cgImage!
    var data = [UInt8](repeating: 0, count: n * n * 4)
    CGContext(data: &data, width: n, height: n, bitsPerComponent: 8, bytesPerRow: n * 4, space: CGColorSpaceCreateDeviceRGB(),
              bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!.draw(c, in: CGRect(x: 0, y: 0, width: n, height: n))
    return (0..<(n * n)).map { data[$0 * 4 + 3] }
}
func turnedAround(_ p: [UInt8], _ n: Int) -> [UInt8] { var q = p; for y in 0..<n { for x in 0..<n { q[y * n + x] = p[y * n + n - 1 - x] } }; return q }
func comparePairs() {
    for (side, way) in pairs { for (points, n) in [(CGFloat(48), 96), (CGFloat(13), 24), (CGFloat(16), 24)] {
        let a = drawn(side, .leftToRight, points, n), b = drawn(way, .leftToRight, points, n), r = drawn(way, .rightToLeft, points, n)
        print("PROBE pair \(side) \(way) at \(points): from the left \(zip(a, b).filter { $0 != $1 }.count) pixels differ, turned \(zip(turnedAround(b, n), r).filter { abs(Int($0) - Int($1)) > 24 }.count) differ from the reflection, which has \(zip(turnedAround(b, n), b).filter { abs(Int($0) - Int($1)) > 24 }.count) of its own")
    } }
}
func drawnTurned(_ i: UIImage) -> UIImage {
    let f = UIGraphicsImageRendererFormat.preferred()
    return UIGraphicsImageRenderer(size: i.size, format: f).image { c in
        c.cgContext.translateBy(x: i.size.width, y: 0); c.cgContext.scaleBy(x: -1, y: 1)
        i.draw(in: CGRect(origin: .zero, size: i.size))
    }.withRenderingMode(.alwaysTemplate)
}
func ways(_ name: String) -> [(String, UIImage)] {
    let plain = UIImage(systemName: name)!
    return [("plain", plain), ("orientation", plain.withHorizontallyFlippedOrientation()),
            ("for rtl", plain.imageFlippedForRightToLeftLayoutDirection()), ("drawn", drawnTurned(plain))]
}
func pixels(_ v: UIView) -> [UInt8] {
    let n = 60
    let f = UIGraphicsImageRendererFormat(); f.scale = 1; f.opaque = false
    let c = UIGraphicsImageRenderer(size: CGSize(width: n, height: n), format: f).image { v.layer.render(in: $0.cgContext) }.cgImage!
    var data = [UInt8](repeating: 0, count: n * n * 4)
    CGContext(data: &data, width: n, height: n, bitsPerComponent: 8, bytesPerRow: n * 4, space: CGColorSpaceCreateDeviceRGB(),
              bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!.draw(c, in: CGRect(x: 0, y: 0, width: n, height: n))
    return (0..<(n * n)).map { data[$0 * 4 + 3] }
}
func mirrored(_ p: [UInt8]) -> [UInt8] { let n = 60; var q = p; for y in 0..<n { for x in 0..<n { q[y * n + x] = p[y * n + n - 1 - x] } }; return q }
func far(_ a: [UInt8], _ b: [UInt8]) -> Int { zip(a, b).filter { abs(Int($0) - Int($1)) > 60 }.count }
func shown(_ i: UIImage, _ way: UITraitEnvironmentLayoutDirection, in host: UIView) -> [UInt8] {
    let v = UIImageView(frame: CGRect(x: 0, y: 0, width: 60, height: 60))
    v.contentMode = .center; v.tintColor = .black; v.traitOverrides.layoutDirection = way
    v.preferredSymbolConfiguration = .init(pointSize: 32)
    host.addSubview(v); v.image = i; v.updateTraitsIfNeeded(); v.layoutIfNeeded()
    let p = pixels(v); v.removeFromSuperview(); return p
}
class Page: UIViewController {
    let button = UIButton(type: .system)
    override func viewDidLoad() {
        view.backgroundColor = .systemBackground
        button.setTitle("Menu", for: .normal)
        button.showsMenuAsPrimaryAction = true
        button.frame = CGRect(x: 150, y: 90, width: 100, height: 40)
        view.addSubview(button)
        let groups = names.map { name in
            UIMenu(title: "", options: [.displayInline, .displayAsPalette], children: ways(name).map { way, image in UIAction(title: way, image: image) { _ in } })
        }
        let rows = ["arrowshape.turn.up.backward", "arrowshape.turn.up.left"].flatMap { name in ways(name).map { way, image in
            UIAction(title: "\(name.suffix(9)) \(way)", image: image) { _ in } } }
        let more = UIMenu(title: "More", image: UIImage(systemName: "folder"), children: [UIAction(title: "In it") { _ in }])
        let on = UIAction(title: "On", state: .on) { _ in }
        button.menu = UIMenu(children: CommandLine.arguments.contains("rows") ? rows + [more, on] : groups)
    }
}
class Scene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        let scene = scene as! UIWindowScene
        let page = Page()
        window = UIWindow(windowScene: scene); window!.rootViewController = page; window!.makeKeyAndVisible()
        if rtl { scene.traitOverrides.layoutDirection = .rightToLeft }
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
            comparePairs()
            for name in names {
                let ltr = shown(UIImage(systemName: name)!, .leftToRight, in: page.view), itself = far(ltr, mirrored(ltr))
                func like(_ p: [UInt8]) -> String {
                    let same = far(p, ltr), turned = far(p, mirrored(ltr))
                    return same == turned ? "even" : same < turned ? "as from the left (\(same),\(turned),\(itself))" : "turned (\(same),\(turned),\(itself))"
                }
                for (way, image) in ways(name) {
                    print("PROBE \(name)\t\(way)\tltr view: \(like(shown(image, .leftToRight, in: page.view)))\trtl view: \(like(shown(image, .rightToLeft, in: page.view)))\tflips \(image.flipsForRightToLeftLayoutDirection)")
                }
            }
            print("PROBE the button goes from right to left: \(page.button.effectiveUserInterfaceLayoutDirection == .rightToLeft)")
            fflush(stdout)
            page.button.performPrimaryAction()
        }
    }
}
class App: UIResponder, UIApplicationDelegate {
    func application(_ a: UIApplication, configurationForConnecting s: UISceneSession, options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let c = UISceneConfiguration(name: nil, sessionRole: s.role); c.delegateClass = Scene.self; return c
    }
}
UIApplicationMain(CommandLine.argc, CommandLine.unsafeArgv, nil, NSStringFromClass(App.self))
