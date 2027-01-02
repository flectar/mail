// Stand-ins for the parts of UIKit that the tests here use, so that Linux can check their types.
@_exported import Foundation

public final class UIColor { public static let systemOrange = UIColor(); public func setFill() {} }
public class CGImage {}
public struct CGColorSpace {}
public func CGColorSpaceCreateDeviceRGB() -> CGColorSpace { CGColorSpace() }
public enum CGImageAlphaInfo: UInt32 { case premultipliedLast }
public final class CGContext {
    public init?(data: UnsafeMutableRawPointer?, width: Int, height: Int, bitsPerComponent: Int, bytesPerRow: Int, space: CGColorSpace, bitmapInfo: UInt32) {}
    public func draw(_ image: CGImage, in rect: CGRect) {}
}
public final class UIImage {
    public init() {}
    public init?(contentsOfFile path: String) {}
    public var cgImage: CGImage?, size = CGSize.zero, scale: CGFloat = 1
    public func pngData() -> Data? { nil }
    public func draw(in rect: CGRect) {}
}
public final class UIGraphicsImageRendererFormat { public init() {}; public var scale: CGFloat = 1 }
public final class UIGraphicsImageRendererContext { public func fill(_ rect: CGRect) {} }
public final class UIGraphicsImageRenderer {
    public init(size: CGSize, format: UIGraphicsImageRendererFormat) {}
    public func image(actions: (UIGraphicsImageRendererContext) -> Void) -> UIImage { UIImage() }
    public func pngData(actions: (UIGraphicsImageRendererContext) -> Void) -> Data { Data() }
}
public final class UIScreen { public static let main = UIScreen(); public var scale: CGFloat = 1 }
public final class UIPasteboard {
    public static let general = UIPasteboard()
    public var string: String?, image: UIImage?, types: [String] = []
    public func setItems(_ items: [[String: Any]]) {}
}
public struct CGVector { public init(dx: CGFloat, dy: CGFloat) {}; public static let zero = CGVector(dx: 0, dy: 0) }
