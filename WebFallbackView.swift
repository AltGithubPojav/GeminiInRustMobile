import SwiftUI
import WebKit

private let geminiURL = URL(string: "https://gemini.google.com/app")!

struct WebFallbackView: View {
    let lifecycle: AppLifecycleManager
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                Text("Google may block sign-in inside apps. If it does, open Gemini in Safari or use an API key. This window forgets your session when closed.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .padding()
                GeminiWebView(suspended: lifecycle.state == .backgrounded)
            }
            .navigationTitle("Gemini web")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Done") { dismiss() } }
                ToolbarItem(placement: .primaryAction) { Link("Open in Safari", destination: geminiURL) }
            }
        }
    }
}

/// Exists only while the sheet is open, the iOS stand-in for suspending a hidden bridge.
struct GeminiWebView: UIViewRepresentable {
    let suspended: Bool

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.load(URLRequest(url: geminiURL))
        return view
    }

    // iOS freezes page timers in the background; media needs an explicit pause.
    func updateUIView(_ view: WKWebView, context: Context) {
        view.setAllMediaPlaybackSuspended(suspended, completionHandler: nil)
    }

    static func dismantleUIView(_ view: WKWebView, coordinator: ()) {
        view.stopLoading()
    }
}
