import AppKit
import SpookyDomain
import SpookyMacAdapters

/// `swift run Spooky` 的原生应用入口。
@main
enum SpookyApplication {
    /// 保持应用委托存活，进入 AppKit 事件循环。
    @MainActor
    static func main() {
        let application = NSApplication.shared
        let legacy = UserDefaultsPersistence(defaults: .standard)
        let persistence = FilePersistenceStore.system(legacyFallback: legacy, migrateImmediately: true)
        let controller = SpookyApplicationController(persistence: persistence)
        application.setActivationPolicy(.regular)
        application.delegate = controller

        withExtendedLifetime(controller) {
            application.run()
        }
    }
}
