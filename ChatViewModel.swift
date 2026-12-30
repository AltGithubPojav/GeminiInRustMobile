import Foundation
import Observation

/// Holds back partial text until a whole sentence (or line) has arrived.
struct StreamFadeBuffer {
    private var pending = ""

    mutating func push(_ chunk: String) -> [String] {
        pending += chunk
        var done: [String] = []
        while let end = boundary() {
            done.append(String(pending[..<end]))
            pending = String(pending[end...])
        }
        return done
    }

    mutating func flush() -> [String] {
        defer { pending = "" }
        return pending.isEmpty ? [] : [pending]
    }

    private func boundary() -> String.Index? {
        var i = pending.startIndex
        while i < pending.endIndex {
            let c = pending[i]
            let next = pending.index(after: i)
            if c.isNewline || "。！？".contains(c) { return next }
            if ".!?".contains(c), next < pending.endIndex, pending[next].isWhitespace {
                return pending.index(after: next)
            }
            i = next
        }
        return nil
    }
}

/// Chat history lives in memory only.
@MainActor @Observable
final class ChatViewModel {
    private(set) var messages: [ChatMessage] = []
    private(set) var isResponding = false
    @ObservationIgnored private var task: Task<Void, Never>?

    func send(_ prompt: String, backend: any GeminiBackend, lifecycle: AppLifecycleManager) {
        guard !prompt.isEmpty, !isResponding else { return }
        messages.append(ChatMessage(role: .user, sentences: [prompt]))
        let history = messages
        isResponding = true
        lifecycle.send(.workStarted)

        task = Task {
            var answer = ChatMessage(role: .model)
            var buffer = StreamFadeBuffer()
            do {
                for try await chunk in backend.reply(to: history) {
                    let ready = buffer.push(chunk)
                    if ready.isEmpty { continue }
                    if answer.sentences.isEmpty { answer.date = Date() }
                    answer.sentences += ready
                    commit(answer)
                }
            } catch {
                if !Task.isCancelled { answer.error = error.localizedDescription }
            }
            if answer.sentences.isEmpty { answer.date = Date() }
            answer.sentences += buffer.flush()
            if !answer.sentences.isEmpty || answer.error != nil { commit(answer) }
            isResponding = false
            lifecycle.send(.workFinished)
        }
    }

    func cancel() { task?.cancel() }
    func clear() { if !isResponding { messages = [] } }

    private func commit(_ message: ChatMessage) {
        if let i = messages.firstIndex(where: { $0.id == message.id }) {
            messages[i] = message
        } else {
            messages.append(message)
        }
    }
}
