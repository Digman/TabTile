// TabTileTestHost：TabTile 集成测试用的目标应用（测试工具，不进产品）。
// 参数：
//   --title <t>        可重复；默认创建一个窗口，标题 tabtile-itest-A
//   --min-size WxH     设置 contentMinSize
//   --max-size WxH     设置 contentMaxSize
//   --fixed            窗口不可调整大小
//   --fullscreen       启动 0.5 秒后让第一个窗口进入原生全屏
//   --no-window        不创建窗口，但激活自己
//   --log-keys <path>  记录 keyDown，每次追加一行 keydown keycode=<n> ctrl=<0/1> alt=<0/1> shift=<0/1> cmd=<0/1>
//   --log-mouse <path> 记录本应用收到的左键按下与松开，每次追加一行 mousedown 或 mouseup
//   --miniaturize      启动 0.5 秒后最小化第一个窗口
//   --hide             启动 0.5 秒后隐藏自己
//   --close <标题>     启动 0.5 秒后关掉该标题的窗口；窗口对象仍保留（与关掉主窗口后仍在后台运行的应用相同）
//   --frame-log <路径>  窗口显示后（最小化之前）每个窗口写一行“标题 宽 高”，取 NSWindow.frame（点，含标题栏）
//   --hang             启动 0.5 秒后让主线程停住 20 秒，模拟无响应的程序
//   --toggle-on-f      按 F 键时切换按键所在窗口的原生全屏
//   --signals          收到 SIGUSR1 时再开一个窗口；收到 SIGUSR2 时主线程停住 20 秒
//   --reopen-window    收到 reopen（例如点 Dock 图标、被再次打开）且没有可见窗口时，开一个标题为 <第一个标题>-reopened 的窗口
import AppKit

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let args = CommandLine.arguments

func value(after flag: String) -> String? {
    guard let i = args.firstIndex(of: flag), i + 1 < args.count else { return nil }
    return args[i + 1]
}

var titles: [String] = []
var i = 0
while i < args.count {
    if args[i] == "--title", i + 1 < args.count { titles.append(args[i + 1]); i += 2 } else { i += 1 }
}
if titles.isEmpty { titles = ["tabtile-itest-A"] }

var minSize: NSSize? = nil
if let s = value(after: "--min-size") {
    let parts = s.split(separator: "x").compactMap { Double($0) }
    if parts.count == 2 { minSize = NSSize(width: parts[0], height: parts[1]) }
}
var maxSize: NSSize? = nil
if let s = value(after: "--max-size") {
    let parts = s.split(separator: "x").compactMap { Double($0) }
    if parts.count == 2 { maxSize = NSSize(width: parts[0], height: parts[1]) }
}
let fixed = args.contains("--fixed")

var windows: [NSWindow] = []

func openWindow(_ title: String, _ k: Int) {
    var style: NSWindow.StyleMask = [.titled, .closable, .miniaturizable]
    if !fixed { style.insert(.resizable) }
    let rect = NSRect(x: 120 + Double(k) * 60, y: 160 + Double(k) * 40, width: 640, height: 420)
    let window = NSWindow(contentRect: rect, styleMask: style, backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.title = title
    window.tabbingMode = .disallowed
    window.collectionBehavior = [.fullScreenPrimary]
    if let m = minSize { window.contentMinSize = m }
    if let m = maxSize { window.contentMaxSize = m }
    window.makeKeyAndOrderFront(nil)
    windows.append(window)
    if let path = value(after: "--frame-log") {
        let line = "\(title) \(Int(window.frame.width)) \(Int(window.frame.height))\n"
        if let h = FileHandle(forWritingAtPath: path) {
            h.seekToEndOfFile()
            h.write(line.data(using: .utf8)!)
            h.closeFile()
        } else {
            FileManager.default.createFile(atPath: path, contents: line.data(using: .utf8))
        }
    }
}

if !args.contains("--no-window") {
    for (k, title) in titles.enumerated() { openWindow(title, k) }
}

if let path = value(after: "--log-keys") {
    FileManager.default.createFile(atPath: path, contents: nil)
    NSEvent.addLocalMonitorForEvents(matching: .keyDown) { e in
        let f = e.modifierFlags
        let b = { (on: Bool) in on ? 1 : 0 }
        let line = "keydown keycode=\(e.keyCode) ctrl=\(b(f.contains(.control))) alt=\(b(f.contains(.option))) shift=\(b(f.contains(.shift))) cmd=\(b(f.contains(.command)))\n"
        if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); h.closeFile() }
        return e
    }
}

if let path = value(after: "--log-mouse") {
    FileManager.default.createFile(atPath: path, contents: nil)
    NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp]) { e in
        let line = e.type == .leftMouseDown ? "mousedown\n" : "mouseup\n"
        if let h = FileHandle(forWritingAtPath: path) { h.seekToEndOfFile(); h.write(line.data(using: .utf8)!); h.closeFile() }
        return e
    }
}

if args.contains("--fullscreen") {
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { windows.first?.toggleFullScreen(nil) }
}
if args.contains("--miniaturize") {
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { windows.first?.miniaturize(nil) }
}
if args.contains("--hide") {
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { app.hide(nil) }
}
if let closeTitle = value(after: "--close") {
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
        windows.first { $0.title == closeTitle }?.performClose(nil)
    }
}
if args.contains("--hang") {
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { Thread.sleep(forTimeInterval: 20) }
}
if args.contains("--toggle-on-f") {
    NSEvent.addLocalMonitorForEvents(matching: .keyDown) { e in
        if e.keyCode == 3 && e.modifierFlags.intersection([.command, .control, .option]).isEmpty {
            (e.window ?? NSApp.keyWindow)?.toggleFullScreen(nil)
            return nil
        }
        return e
    }
}
var signalSources: [DispatchSourceSignal] = []
if args.contains("--signals") {
    for (sig, action) in [(SIGUSR1, { openWindow("\(titles[0])-\(windows.count + 1)", windows.count) }),
                          (SIGUSR2, { Thread.sleep(forTimeInterval: 20) })] as [(Int32, () -> Void)] {
        signal(sig, SIG_IGN)
        let source = DispatchSource.makeSignalSource(signal: sig, queue: .main)
        source.setEventHandler(handler: action)
        source.resume()
        signalSources.append(source)
    }
}

app.activate(ignoringOtherApps: true)
/// 处理 reopen：没有可见窗口时开一个窗口（与多数应用点 Dock 图标时显示主窗口的行为相同）。
final class ReopenDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag { openWindow("\(titles[0])-reopened", windows.count) }
        return true
    }
}
let reopenDelegate = ReopenDelegate()
if args.contains("--reopen-window") { app.delegate = reopenDelegate }

app.run()
