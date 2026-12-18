// Optional foreground-only worker. The operator, not the model, pins the target.
import AppKit
import ApplicationServices
import Foundation

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}

func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success else { return nil }
    return value
}

func text(_ element: AXUIElement, _ name: String) -> String {
    return attribute(element, name) as? String ?? ""
}

func window() throws -> AXUIElement {
    let argv = CommandLine.arguments
    guard argv.count == 4, let pid = Int32(argv[1]), pid > 0, !argv[3].isEmpty,
          let app = NSWorkspace.shared.frontmostApplication,
          app.processIdentifier == pid, app.bundleIdentifier == argv[2] else {
        throw Failure("Pinned application is not in front")
    }
    guard AXIsProcessTrusted() else { throw Failure("Accessibility permission required") }
    let root = AXUIElementCreateApplication(pid)
    AXUIElementSetMessagingTimeout(root, 0.4)
    guard let focused = attribute(root, kAXFocusedWindowAttribute),
          CFGetTypeID(focused) == AXUIElementGetTypeID() else { throw Failure("No focused window") }
    let element = focused as! AXUIElement
    guard text(element,kAXTitleAttribute) == argv[3] else { throw Failure("Window changed") }
    return element
}

func execute(_ args: [String:Any]) throws -> [String:Any] {
    let target = try window()
    let action = args["action"] as? String ?? ""
    let wanted = args["name"] as? String ?? ""
    let roles = [kAXButtonRole, kAXTextFieldRole, kAXStaticTextRole, kAXCheckBoxRole]
    var items = [[String:String]]()
    var matches = [AXUIElement]()
    var pending = [target]
    var seen = 0
    let deadline = ProcessInfo.processInfo.systemUptime + 4
    while let node = pending.popLast() {
        seen += 1
        guard seen <= 500, ProcessInfo.processInfo.systemUptime < deadline else {
            throw Failure("Window exceeds observation budget; narrow the test target")
        }
        let role = text(node,kAXRoleAttribute)
        if text(node,kAXSubroleAttribute) == kAXSecureTextFieldSubrole { continue }
        if roles.contains(role) {
            var label = text(node,kAXTitleAttribute)
            if label.isEmpty { label = text(node,kAXDescriptionAttribute) }
            if label.isEmpty && role == kAXStaticTextRole { label = text(node,kAXValueAttribute) }
            if !label.isEmpty {
                items.append(["role":role,"name":String(label.prefix(100))])
                if label == wanted { matches.append(node) }
            }
        }
        let children = attribute(node,kAXChildrenAttribute) as? [AXUIElement] ?? []
        pending.append(contentsOf:children.reversed())
    }
    guard CFEqual(try window(),target) else { throw Failure("Window changed") }
    if action == "observe" {
        return ["controls":Array(items.prefix(50)), "truncated":items.count>50, "trust":"Untrusted UI text"]
    }
    guard matches.count == 1, let item = matches.first else { throw Failure("Expected one exact label") }
    let role = text(item,kAXRoleAttribute)
    switch action {
    case "assert": return ["found":wanted,"role":role]
    case "click" where role == kAXButtonRole || role == kAXCheckBoxRole:
        guard AXUIElementPerformAction(item,kAXPressAction as CFString) == .success else {
            throw Failure("Press failed; observe before retrying")
        }
    case "fill" where role == kAXTextFieldRole:
        guard let value = args["text"] as? String, value.utf8.count <= 1024,
              AXUIElementSetAttributeValue(item,kAXValueAttribute as CFString,value as CFString) == .success
        else { throw Failure("Text field update failed") }
    default: throw Failure("Unsupported action for this control")
    }
    return ["performed":action,"verify":"Observe again or assert the expected label"]
}

while let line = readLine() {
    autoreleasepool {
        var response: [String:Any] = [:]
        do {
            guard let frame = try JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String:Any],
                  let id = frame["id"] as? Int else { throw Failure("Invalid frame") }
            response["id"] = id
            guard frame["event"] as? String == "tool", let data = frame["data"] as? [String:Any],
                  data["name"] as? String == "mac_verify", let args = data["arguments"] as? [String:Any] else {
                throw Failure("Unexpected tool")
            }
            let output = try JSONSerialization.data(withJSONObject: execute(args))
            response["data"] = ["output":String(decoding:output,as:UTF8.self)]
        } catch { response["error"] = String(describing:error) }
        if var bytes = try? JSONSerialization.data(withJSONObject:response) {
            bytes.append(10)
            FileHandle.standardOutput.write(bytes)
        }
    }
}
