import SwiftUI

@main
struct GeminiLiteApp: App {
    @State private var lifecycle = AppLifecycleManager()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            ContentView(lifecycle: lifecycle)
                .task { lifecycle.send(.interaction) }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .background { lifecycle.send(.enteredBackground) }
            if phase == .active { lifecycle.send(.enteredForeground) }
        }
    }
}
