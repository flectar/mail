// Gets the simulator ready for the app, under the app's own identifier. iphone.py
// starts it and then installs the app over it.
//
// It has no window: iOS 27 ends an app built for it that has one without scenes.
import Foundation
import Security
import UserNotifications

@main struct Helper {
    static func main() {
        let given = ProcessInfo.processInfo.environment
        var said: [String] = []
        // The demo accounts' made-up password, as the app's own entries: the account's
        // number and what the password is for.
        for line in given["ENTRIES"]!.split(separator: "\n") {
            let parts = line.split(separator: " ")
            let entry: [CFString: Any] = [
                kSecClass: kSecClassGenericPassword, kSecAttrService: "com.flectar.mail.account.\(parts[0])",
                kSecAttrAccount: String(parts[1]),
            ]
            SecItemDelete(entry as CFDictionary)
            let kept = entry.merging([
                kSecValueData: Data(given["PASSWORD"]!.utf8),
                kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
            ]) { $1 }
            said.append("\(line): \(SecItemAdd(kept as CFDictionary, nil))")
        }
        // Permission for quiet notifications, which iOS gives without a question.
        // The app then has no question of its own to put before the list.
        let center = UNUserNotificationCenter.current()
        let answered = DispatchSemaphore(value: 0)
        center.requestAuthorization(options: [.provisional, .alert, .sound, .badge]) { allowed, _ in
            said.append("notifications: \(allowed)")
            answered.signal()
        }
        if answered.wait(timeout: .now() + 20) == .timedOut { said.append("notifications: no answer") }
        let folder = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        try? said.joined(separator: "\n").write(to: folder.appendingPathComponent("said.txt"), atomically: true, encoding: .utf8)
        // iphone.py ends it.
        Thread.sleep(forTimeInterval: 60)
    }
}
