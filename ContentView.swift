import SwiftUI

struct ContentView: View {
    let lifecycle: AppLifecycleManager
    @State private var chat = ChatViewModel()
    @State private var draft = ""
    @State private var apiKey = KeyStore.load() ?? ""
    @AppStorage("model") private var model = "gemini-3.8-flash"
    @State private var showSettings = false
    @State private var showWeb = false

    private var backend: any GeminiBackend {
        if apiKey.isEmpty { return MockGeminiBackend() }
        return APIGeminiBackend(apiKey: apiKey, model: model)
    }

    private var isThinking: Bool { chat.isResponding && chat.messages.last?.role == .user }

    var body: some View {
        NavigationStack {
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 10) {
                        if chat.messages.isEmpty {
                            Text("What can I help with?")
                                .font(.title2)
                                .frame(maxWidth: .infinity)
                                .padding(.top, 120)
                        }
                        ForEach(chat.messages) { BubbleSpringView(message: $0) }
                        if isThinking { thinkingPill }
                        Color.clear.frame(height: 1).id("end")
                    }
                    .padding()
                }
                .scrollDismissesKeyboard(.interactively)
                .simultaneousGesture(DragGesture(minimumDistance: 20).onEnded { _ in
                    lifecycle.send(.interaction)
                })
                .onTapGesture { lifecycle.send(.interaction) }
                .onChange(of: chat.messages) { _, _ in
                    withAnimation(.easeOut) { proxy.scrollTo("end", anchor: .bottom) }
                }
            }
            .safeAreaInset(edge: .bottom) { composer }
            .navigationTitle(apiKey.isEmpty ? "Gemini (demo)" : "Gemini")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("New chat", systemImage: "square.and.pencil") { chat.clear() }
                        .disabled(chat.isResponding)
                }
                ToolbarItemGroup(placement: .topBarTrailing) {
                    Button("Gemini web", systemImage: "globe") { showWeb = true }
                    Button("Settings", systemImage: "gearshape") { showSettings = true }
                }
            }
        }
        .onChange(of: draft) { _, _ in lifecycle.send(.interaction) }
        .sheet(isPresented: $showSettings) { SettingsView(apiKey: $apiKey, model: $model) }
        .sheet(isPresented: $showWeb) { WebFallbackView(lifecycle: lifecycle) }
    }

    private var thinkingPill: some View {
        Text("Thinking…")
            .font(.subheadline)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            .background(Color(.secondarySystemBackground), in: Capsule())
            .background(AuroraShaderView(animating: lifecycle.isAnimating, cornerRadius: 18))
    }

    private var composer: some View {
        HStack(alignment: .bottom, spacing: 8) {
            TextField("Ask Gemini", text: $draft, axis: .vertical)
                .lineLimit(1...5)
                .padding(.vertical, 6)
            Button(chat.isResponding ? "Stop" : "Send",
                   systemImage: chat.isResponding ? "stop.circle.fill" : "arrow.up.circle.fill") {
                if chat.isResponding { chat.cancel() } else { send() }
            }
            .labelStyle(.iconOnly)
            .font(.title)
            .disabled(!chat.isResponding && draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 6)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 26, style: .continuous))
        .background(AuroraShaderView(animating: lifecycle.isAnimating))
        .padding(12)
    }

    private func send() {
        let prompt = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        draft = ""
        chat.send(prompt, backend: backend, lifecycle: lifecycle)
    }
}

struct SettingsView: View {
    @Binding var apiKey: String
    @Binding var model: String
    @Environment(\.dismiss) private var dismiss
    @State private var entry = ""
    @State private var failed = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    SecureField("API key", text: $entry)
                    TextField("Model ID", text: $model)
                } footer: {
                    Text("The key stays in this device’s Keychain. Leave it empty for demo mode. On Google’s free API tier, your chats may be used to improve its products and read by human reviewers (terms differ in the EEA, UK and Switzerland).")
                }
                if failed { Text("Couldn’t save to the Keychain.").foregroundStyle(.red) }
            }
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .navigationTitle("Settings")
            .toolbar {
                Button("Save") {
                    let key = entry.trimmingCharacters(in: .whitespacesAndNewlines)
                    if KeyStore.save(key) {
                        apiKey = key
                        dismiss()
                    } else {
                        failed = true
                    }
                }
            }
        }
        .onAppear { entry = apiKey }
    }
}
