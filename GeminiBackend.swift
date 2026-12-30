import Foundation
import Security

struct ChatMessage: Identifiable, Equatable, Sendable {
    enum Role: String, Sendable { case user, model }
    let id = UUID()
    let role: Role
    var date = Date()
    var sentences: [String] = []
    var error: String?
    var text: String { sentences.joined() }
}

/// The UI knows only this protocol, never the transport.
protocol GeminiBackend: Sendable {
    func reply(to history: [ChatMessage]) -> AsyncThrowingStream<String, Error>
}

struct MockGeminiBackend: GeminiBackend {
    func reply(to history: [ChatMessage]) -> AsyncThrowingStream<String, Error> {
        let prompt = history.last(where: { $0.role == .user })?.text ?? ""
        let text = "This is demo mode. You said: “\(prompt)”. Add an API key in Settings to talk to Gemini. Each sentence fades in as it completes."
        return AsyncThrowingStream { continuation in
            let task = Task {
                for word in text.split(separator: " ") {
                    try? await Task.sleep(for: .milliseconds(60))
                    if Task.isCancelled { break }
                    continuation.yield("\(word) ")
                }
                continuation.finish()
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}

enum BackendError: LocalizedError {
    case http(Int, String), emptyReply
    var errorDescription: String? {
        switch self {
        case .http(let code, let detail): return "Gemini API error \(code): \(detail)"
        case .emptyReply: return "Gemini returned no text. It may have been blocked."
        }
    }
}

struct APIGeminiBackend: GeminiBackend {
    let apiKey: String
    let model: String

    // Ephemeral: no on-disk cache, cookies or credentials.
    private static let session = URLSession(configuration: .ephemeral)

    private struct Part: Codable { var text: String? }
    private struct Turn: Codable { var role: String?; var parts: [Part]? }
    private struct Body: Encodable { var systemInstruction: Turn; var contents: [Turn] }
    private struct Chunk: Decodable {
        struct Candidate: Decodable { var content: Turn? }
        var candidates: [Candidate]?
    }
    private struct Failure: Decodable {
        struct Detail: Decodable { var message: String }
        var error: Detail
    }

    private func request(for history: [ChatMessage]) throws -> URLRequest {
        let id = model.trimmingCharacters(in: .whitespacesAndNewlines)
        let base = "https://generativelanguage.googleapis.com/v1beta/models/"
        guard let url = URL(string: base + id + ":streamGenerateContent?alt=sse") else {
            throw URLError(.badURL)
        }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(apiKey, forHTTPHeaderField: "x-goog-api-key")
        let turns = history.filter { !$0.text.isEmpty }
            .map { Turn(role: $0.role.rawValue, parts: [Part(text: $0.text)]) }
        let system = Turn(parts: [Part(text: "Answer in plain text without Markdown.")])
        request.httpBody = try JSONEncoder().encode(Body(systemInstruction: system, contents: turns))
        return request
    }

    func reply(to history: [ChatMessage]) -> AsyncThrowingStream<String, Error> {
        AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    let (bytes, response) = try await Self.session.bytes(for: request(for: history))
                    let status = (response as? HTTPURLResponse)?.statusCode ?? 0
                    guard status == 200 else {
                        var body = ""
                        for try await line in bytes.lines { body += line }
                        let failure = try? JSONDecoder().decode(Failure.self, from: Data(body.utf8))
                        throw BackendError.http(status, failure?.error.message ?? "request failed")
                    }
                    var received = false
                    for try await line in bytes.lines where line.hasPrefix("data:") {
                        let chunk = try JSONDecoder().decode(Chunk.self, from: Data(line.dropFirst(5).utf8))
                        let text = (chunk.candidates?.first?.content?.parts ?? []).compactMap(\.text).joined()
                        if !text.isEmpty {
                            received = true
                            continuation.yield(text)
                        }
                    }
                    if !received { throw BackendError.emptyReply }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}

enum KeyStore {
    private static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "gemini-api-key"]
    }

    static func load() -> String? {
        var q = query
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &item) == errSecSuccess,
              let data = item as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func save(_ key: String) -> Bool {
        SecItemDelete(query as CFDictionary)
        if key.isEmpty { return true }
        var q = query
        q[kSecValueData as String] = Data(key.utf8)
        q[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        return SecItemAdd(q as CFDictionary, nil) == errSecSuccess
    }
}
