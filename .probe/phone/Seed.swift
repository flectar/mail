// Lays the demo accounts' made-up passwords into the simulator's keychain, as
// the app's own entries, before the app itself is installed over this one.
import Foundation
import Security
import UIKit

@main class Seed: UIResponder, UIApplicationDelegate {
    func application(_ app: UIApplication, didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        var said = ""
        for number in 1...2 {
            let item: [CFString: Any] = [
                kSecClass: kSecClassGenericPassword, kSecAttrService: "com.flectar.mail.account.\(number)", kSecAttrAccount: "password",
            ]
            SecItemDelete(item as CFDictionary)
            var whole = item
            whole[kSecValueData] = Data("demo".utf8)
            whole[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            said += "\(SecItemAdd(whole as CFDictionary, nil)) "
        }
        try? said.write(to: FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0].appendingPathComponent("seeded.txt"), atomically: true, encoding: .utf8)
        return true
    }
}
