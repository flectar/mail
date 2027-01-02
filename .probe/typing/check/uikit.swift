// Stand-ins for the parts of UIKit that the tests here use, so that Linux can check their types.
@_exported import Foundation

public final class UIPasteboard {
    public static let general = UIPasteboard()
    public var string: String?
}
public struct CGVector { public init(dx: CGFloat, dy: CGFloat) {}; public static let zero = CGVector(dx: 0, dy: 0) }
public enum UIDeviceOrientation: Int { case unknown, portrait, portraitUpsideDown, landscapeLeft, landscapeRight, faceUp, faceDown }
