use core_foundation::{
    array::{CFArray, CFArrayRef},
    base::{CFType, CFTypeRef, TCFType},
    boolean::CFBoolean,
    string::{CFString, CFStringRef},
};
use core_graphics::{
    event::{CGEvent, CGEventFlags},
    event_source::{CGEventSource, CGEventSourceStateID},
};
use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::ProtocolObject,
};
use objc2_app_kit::{
    NSApplicationActivationOptions, NSPasteboard, NSPasteboardContentsOptions, NSPasteboardItem,
    NSPasteboardWriting, NSRunningApplication,
};
use objc2_foundation::{NSArray, NSData, NSString};
use pocket_protocol::{
    Action, ActionRequest, ActionResult, App, Key, Session, Sessions, Snapshot, validate_text,
};
use std::{
    collections::HashMap,
    ffi::c_void,
    ptr, thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type AxRef = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AxRef;
    fn AXUIElementCreateSystemWide() -> AxRef;
    fn AXUIElementGetPid(element: AxRef, pid: *mut i32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: AxRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementPerformAction(element: AxRef, action: CFStringRef) -> i32;
    fn AXUIElementSetAttributeValue(
        element: AxRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: AxRef, timeout: f32) -> i32;
}

const LIMIT: usize = 128 * 1024;
const CMD: CGEventFlags = CGEventFlags::CGEventFlagCommand;
const SHIFT: CGEventFlags = CGEventFlags::CGEventFlagShift;
const CTRL: CGEventFlags = CGEventFlags::CGEventFlagControl;

pub fn with_pool(f: impl FnOnce()) {
    autoreleasepool(|_| f());
}

#[derive(Clone)]
struct Ax(CFType);

impl Ax {
    fn app(pid: i32) -> Result<Self, String> {
        let value = unsafe { AXUIElementCreateApplication(pid) };
        Self::from_owned(value)
    }

    fn from_owned(value: AxRef) -> Result<Self, String> {
        if value.is_null() {
            return Err("无法连接 macOS 辅助功能接口".into());
        }
        let result = Self(unsafe { CFType::wrap_under_create_rule(value) });
        unsafe {
            AXUIElementSetMessagingTimeout(result.raw(), 1.0);
        }
        Ok(result)
    }

    fn raw(&self) -> AxRef {
        self.0.as_CFTypeRef()
    }

    fn attr(&self, name: &str) -> Result<Option<CFType>, String> {
        let name = CFString::new(name);
        let mut result: CFTypeRef = ptr::null();
        let code = unsafe {
            AXUIElementCopyAttributeValue(self.raw(), name.as_concrete_TypeRef(), &mut result)
        };
        match code {
            0 if !result.is_null() => Ok(Some(unsafe { CFType::wrap_under_create_rule(result) })),
            0 | -25205 | -25212 => Ok(None),
            -25204 => Err("终端暂时没有响应。请在电脑上检查窗口或解锁屏幕。".into()),
            -25202 => Err("该终端窗口已经关闭，请刷新窗口列表。".into()),
            -25211 => Err(permission_error()),
            _ => Err(format!("无法读取终端窗口（macOS AX {code}）")),
        }
    }

    fn text(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self
            .attr(name)?
            .and_then(|value| value.downcast::<CFString>().map(|s| s.to_string())))
    }

    fn children(&self, name: &str) -> Result<Vec<Ax>, String> {
        let Some(value) = self.attr(name)? else {
            return Ok(Vec::new());
        };
        if value.type_of() != CFArray::<CFType>::type_id() {
            return Ok(Vec::new());
        }
        let array =
            unsafe { CFArray::<CFType>::wrap_under_get_rule(value.as_CFTypeRef() as CFArrayRef) };
        Ok(array.iter().map(|item| Ax((*item).clone())).collect())
    }

    fn raise(&self) -> Result<(), String> {
        let action = CFString::new("AXRaise");
        let code = unsafe { AXUIElementPerformAction(self.raw(), action.as_concrete_TypeRef()) };
        if code == 0 {
            Ok(())
        } else {
            Err(format!("无法切换到指定窗口（macOS AX {code}）"))
        }
    }
}

#[derive(Clone)]
struct Target {
    id: String,
    app: App,
    pid: i32,
    application: Ax,
    window: Ax,
    running: Retained<NSRunningApplication>,
}

impl Target {
    fn session(&self) -> Result<Session, String> {
        Ok(Session {
            id: self.id.clone(),
            app: self.app,
            title: self
                .window
                .text("AXTitle")?
                .unwrap_or_else(|| self.app.name().into()),
            detail: "当前窗口的活动标签 / 面板".into(),
        })
    }

    fn focused(&self) -> bool {
        if self.running.isTerminated() {
            return false;
        }
        let Ok(system) = Ax::from_owned(unsafe { AXUIElementCreateSystemWide() }) else {
            return false;
        };
        let Ok(Some(focused_app)) = system.attr("AXFocusedApplication") else {
            return false;
        };
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(focused_app.as_CFTypeRef(), &mut pid) } != 0
            || pid != self.pid
        {
            return false;
        }
        let Ok(Some(window)) = self.application.attr("AXFocusedWindow") else {
            return false;
        };
        window == self.window.0
    }

    fn focus(&self) -> Result<(), String> {
        if self.running.isTerminated() {
            return Err("终端应用已退出，请刷新列表。".into());
        }
        if self.focused() {
            return Ok(());
        }
        self.window.raise()?;
        #[allow(deprecated)]
        if !self
            .running
            .activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps)
        {
            return Err("无法激活终端，请在电脑上解锁并打开该窗口。".into());
        }
        // Activation is async; a fixed delay could send input to whichever window wins.
        let deadline = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < deadline {
            if self.focused() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err("未确认指定终端获得焦点，已取消操作。请检查锁屏、弹窗或其它窗口。".into())
    }

    fn key(&self, code: u16, flags: CGEventFlags) -> Result<(), String> {
        if !self.focused() {
            return Err("电脑焦点已改变，已停止发送。请重新读取输出。".into());
        }
        let source =
            CGEventSource::new(CGEventSourceStateID::Private).map_err(|_| "无法创建键盘事件")?;
        let down = CGEvent::new_keyboard_event(source.clone(), code, true)
            .map_err(|_| "无法创建键盘事件")?;
        let up =
            CGEvent::new_keyboard_event(source, code, false).map_err(|_| "无法创建键盘事件")?;
        down.set_flags(flags);
        up.set_flags(flags);
        down.post_to_pid(self.pid);
        up.post_to_pid(self.pid);
        Ok(())
    }
}

mod keycode {
    pub const A: u16 = 0;
    pub const C: u16 = 8;
    pub const V: u16 = 9;
    pub const L: u16 = 37;
    pub const RETURN: u16 = 36;
    pub const UP: u16 = 126;
}

// Restoring before the paste is consumed would let Enter run the user's own clipboard.
const PASTE_SETTLE: Duration = Duration::from_millis(1000);
const PLAIN_TEXT: &str = "public.utf8-plain-text";
const PRIVATE_MARKERS: [&str; 2] = [
    "org.nspasteboard.TransientType",
    "org.nspasteboard.ConcealedType",
];

struct SavedClipboard(Vec<Vec<(Retained<NSString>, Retained<NSData>)>>);

impl SavedClipboard {
    fn capture(board: &NSPasteboard) -> Self {
        let items = board
            .pasteboardItems()
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        item.types()
                            .iter()
                            .filter_map(|kind| item.dataForType(&kind).map(|data| (kind, data)))
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self(items)
    }

    fn restore(self, board: &NSPasteboard) {
        board.clearContents();
        let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = self
            .0
            .into_iter()
            .filter(|representations| !representations.is_empty())
            .map(|representations| {
                let item = NSPasteboardItem::new();
                for (kind, data) in representations {
                    item.setData_forType(&data, &kind);
                }
                ProtocolObject::from_retained(item)
            })
            .collect();
        if !items.is_empty() {
            board.writeObjects(&NSArray::from_retained_slice(&items));
        }
    }
}

struct PendingRestore {
    saved: SavedClipboard,
    written: isize,
    at: Instant,
    pid: i32,
}

#[derive(Default)]
pub struct Desktop {
    targets: HashMap<String, Target>,
    // Text area identity follows the selected tab; titles change with the running process.
    bound: HashMap<String, Ax>,
    pending: Option<PendingRestore>,
}

impl Desktop {
    pub fn sessions(&mut self) -> Result<Sessions, String> {
        require_permission()?;
        let mut found = HashMap::new();
        let mut sessions = Vec::new();
        let mut warnings = Vec::new();
        for (bundle, app) in [
            ("dev.warp.Warp-Stable", App::Warp),
            ("com.apple.Terminal", App::Terminal),
        ] {
            for running in NSRunningApplication::runningApplicationsWithBundleIdentifier(
                &NSString::from_str(bundle),
            )
            .iter()
            {
                let pid = running.processIdentifier();
                let windows = match Ax::app(pid).and_then(|application| {
                    application.children("AXWindows").map(|w| (application, w))
                }) {
                    Ok(found) => found,
                    Err(error) => {
                        warnings.push(format!("{}: {error}", app.name()));
                        continue;
                    }
                };
                let (application, windows) = windows;
                for window in windows {
                    if !matches!(window.text("AXSubrole"), Ok(Some(role)) if role == "AXStandardWindow")
                    {
                        continue;
                    }
                    let id = match self
                        .targets
                        .values()
                        .find(|old| old.pid == pid && old.window.0 == window.0)
                    {
                        Some(old) => old.id.clone(),
                        None => random_id()?,
                    };
                    let target = Target {
                        id: id.clone(),
                        app,
                        pid,
                        application: application.clone(),
                        window,
                        running: running.clone(),
                    };
                    let Ok(session) = target.session() else {
                        continue;
                    };
                    sessions.push(session);
                    found.insert(id, target);
                }
            }
        }
        self.bound.retain(|id, _| found.contains_key(id));
        self.targets = found;
        sessions.sort_by(|a, b| a.app.cmp(&b.app).then(a.id.cmp(&b.id)));
        warnings
            .push("按窗口连接当前标签 / 面板；读取 Warp 会切换焦点并短暂占用电脑剪贴板。".into());
        Ok(Sessions {
            sessions,
            notice: Some(warnings.join("\n")),
        })
    }

    fn target(&self, id: &str) -> Result<Target, String> {
        require_permission()?;
        self.targets
            .get(id)
            .cloned()
            .ok_or_else(|| "窗口不存在或服务已重启，请刷新窗口列表。".into())
    }

    pub fn snapshot(&mut self, id: &str) -> Result<Snapshot, String> {
        let target = self.target(id)?;
        let text = match target.app {
            App::Warp => {
                let before = target.session()?;
                target.focus()?;
                let text = self.copy_warp(&target)?;
                if stable_title(&target.session()?.title) != stable_title(&before.title) {
                    return Err("读取期间活动标签已改变，请重新刷新。".into());
                }
                text
            }
            App::Hosted => return Err("托管终端不经过辅助功能读取。".into()),
            App::Terminal => {
                self.settle_clipboard(false);
                let area = terminal_area(&target.window)?;
                let text = area.text("AXValue")?.ok_or("无法读取 Terminal 文本区。")?;
                self.bound.insert(id.to_owned(), area);
                text
            }
        };
        let (text, truncated) = tail(text, LIMIT);
        Ok(Snapshot {
            session: target.session()?,
            text,
            truncated,
            captured_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        })
    }

    fn verify_target(&self, target: &Target, expected_title: &str) -> Result<(), String> {
        if target.app == App::Terminal
            && let Some(bound) = self.bound.get(&target.id)
        {
            return if terminal_area(&target.window)?.0 == bound.0 {
                Ok(())
            } else {
                Err("活动标签已改变，请先刷新输出再操作。".into())
            };
        }
        if stable_title(&target.session()?.title) != stable_title(expected_title) {
            return Err("活动标签或窗口标题已改变，请先刷新输出再操作。".into());
        }
        Ok(())
    }

    pub fn action(&mut self, id: &str, request: ActionRequest) -> Result<ActionResult, String> {
        let target = self.target(id)?;
        self.verify_target(&target, &request.expected_title)?;
        target.focus()?;
        self.verify_target(&target, &request.expected_title)?;
        if target.app == App::Terminal {
            focus_terminal_input(&target)?;
        }
        match request.action {
            Action::Text { text, enter } => {
                validate_text(&text)?;
                if target.app == App::Warp {
                    target.key(keycode::L, CMD)?;
                }
                self.write_private_text(&text, target.pid)?;
                target.key(keycode::V, CMD)?; // Paste, not typing: IME-safe and no shell interpolation.
                if enter {
                    target.key(keycode::RETURN, CGEventFlags::empty())?;
                }
            }
            Action::Key { key } => {
                if target.app == App::Warp && !key.is_navigation() {
                    target.key(keycode::L, CMD)?;
                }
                let (code, flags) = key_event(key, target.app)?;
                target.key(code, flags)?;
            }
        }
        Ok(ActionResult {
            message: "已发送。请查看输出确认结果；不会自动重发。".into(),
        })
    }

    pub fn idle(&mut self) {
        self.settle_clipboard(false);
    }

    fn write_private_text(&mut self, text: &str, pid: i32) -> Result<(), String> {
        let board = NSPasteboard::generalPasteboard();
        // Never capture our own unrestored transient text as the user's clipboard.
        let saved = match self.pending.take() {
            Some(pending) if board.changeCount() == pending.written => pending.saved,
            _ => SavedClipboard::capture(&board),
        };
        board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
        let written =
            board.setString_forType(&NSString::from_str(text), &NSString::from_str(PLAIN_TEXT));
        for marker in PRIVATE_MARKERS {
            board.setData_forType(Some(&NSData::new()), &NSString::from_str(marker));
        }
        self.pending = Some(PendingRestore {
            saved,
            written: board.changeCount(),
            at: Instant::now(),
            pid,
        });
        if written {
            Ok(())
        } else {
            self.settle_clipboard(true);
            Err("无法写入电脑剪贴板，未发送输入。".into())
        }
    }

    fn settle_clipboard(&mut self, consumed: bool) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let board = NSPasteboard::generalPasteboard();
        if board.changeCount() != pending.written {
            return;
        }
        if consumed || (pending.at.elapsed() >= PASTE_SETTLE && responsive(pending.pid)) {
            pending.saved.restore(&board);
        } else {
            self.pending = Some(pending);
        }
    }

    fn copy_warp(&mut self, target: &Target) -> Result<String, String> {
        let board = NSPasteboard::generalPasteboard();
        let saved = match self.pending.take() {
            Some(pending) if board.changeCount() == pending.written => pending.saved,
            _ => SavedClipboard::capture(&board),
        };
        board.clearContents();
        let change = board.changeCount();
        let result = (|| {
            target.key(keycode::UP, CMD)?;
            target.key(keycode::A, CMD)?;
            target.key(keycode::C, CMD)?;
            let deadline = Instant::now() + Duration::from_millis(1500);
            loop {
                if !target.focused() {
                    return Err("复制时焦点发生变化，请重新读取。".to_owned());
                }
                if board.changeCount() != change {
                    return board
                        .stringForType(&NSString::from_str(PLAIN_TEXT))
                        .map(|s| s.to_string())
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            "Warp 没有复制出可读文本。请检查活动面板和快捷键；全屏 TUI 可能不支持块复制。"
                                .into()
                        });
                }
                if Instant::now() >= deadline {
                    return Err(
                        "未收到 Warp 复制结果。请检查快捷键、活动面板或 macOS 剪贴板权限。".into(),
                    );
                }
                thread::sleep(Duration::from_millis(5));
            }
        })();
        if result.is_ok() {
            // Warp handles events in order, so a finished Cmd+C proves the paste was consumed.
            saved.restore(&board);
        } else {
            self.pending = Some(PendingRestore {
                saved,
                written: board.changeCount(),
                at: Instant::now(),
                pid: target.pid,
            });
        }
        if target.focused() {
            target.key(keycode::L, CMD)?;
        }
        result
    }
}

// Agents animate a status glyph in front of the title; only the text names the tab.
fn stable_title(title: &str) -> &str {
    title.trim_start_matches(|c: char| !c.is_alphanumeric())
}

fn random_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "无法生成窗口标识")?;
    Ok(format!(
        "window-{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

fn responsive(pid: i32) -> bool {
    Ax::app(pid).is_ok_and(|app| app.attr("AXRole").is_ok_and(|role| role.is_some()))
}

fn focus_terminal_input(target: &Target) -> Result<(), String> {
    let area = terminal_area(&target.window)?;
    if target.application.attr("AXFocusedUIElement")?.as_ref() == Some(&area.0) {
        return Ok(());
    }
    let focused = CFString::new("AXFocused");
    let code = unsafe {
        AXUIElementSetAttributeValue(
            area.raw(),
            focused.as_concrete_TypeRef(),
            CFBoolean::true_value().as_CFTypeRef(),
        )
    };
    if code != 0 {
        return Err("无法聚焦 Terminal 输入区，请在电脑上关闭搜索栏或弹窗后重试。".into());
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if !target.focused() {
            break;
        }
        if target.application.attr("AXFocusedUIElement")?.as_ref() == Some(&area.0) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err("未确认 Terminal 输入区获得焦点，未发送按键。".into())
}

fn terminal_area(window: &Ax) -> Result<Ax, String> {
    let mut pending = vec![(window.clone(), 0)];
    let mut visited = 0;
    while let Some((element, depth)) = pending.pop() {
        visited += 1;
        if visited > 512 || depth > 20 {
            continue;
        }
        if element.text("AXRole")?.as_deref() == Some("AXTextArea") {
            return Ok(element);
        }
        pending.extend(
            element
                .children("AXChildren")?
                .into_iter()
                .map(|child| (child, depth + 1)),
        );
    }
    Err("这个 Terminal 窗口没有可读的终端文本区。请关闭弹窗并选择一个终端标签。".into())
}

fn require_permission() -> Result<(), String> {
    if unsafe { AXIsProcessTrusted() } {
        Ok(())
    } else {
        Err(permission_error())
    }
}

fn permission_error() -> String {
    "需要 macOS 辅助功能权限：系统设置 → 隐私与安全性 → 辅助功能，允许启动本服务的终端或 pocket-terminal，然后重启服务。".into()
}

fn key_event(key: Key, app: App) -> Result<(u16, CGEventFlags), String> {
    let warp = app.supports_panes();
    let none = CGEventFlags::empty();
    Ok(match key {
        Key::Enter => (keycode::RETURN, none),
        Key::Interrupt => (keycode::C, CTRL),
        Key::Tab => (48, none),
        Key::BackTab => (48, SHIFT),
        Key::Escape => (53, none),
        Key::Up => (keycode::UP, none),
        Key::Down => (125, none),
        Key::Left => (123, none),
        Key::Right => (124, none),
        Key::NextTab => (30, CMD | SHIFT),
        Key::PreviousTab => (33, CMD | SHIFT),
        Key::NextPane if warp => (30, CMD),
        Key::PreviousPane if warp => (33, CMD),
        Key::NextPane | Key::PreviousPane => {
            return Err("Terminal 的拆分视图不是独立会话，请使用切换标签。".into());
        }
    })
}

fn tail(text: String, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text, false);
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (text[start..].to_owned(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_tail_preserves_utf8() {
        assert_eq!(tail("abc手机终端".into(), 7), ("终端".into(), true));
        assert_eq!(tail("ok".into(), 7), ("ok".into(), false));
    }
    #[test]
    fn status_glyphs_do_not_change_the_target() {
        assert_eq!(stable_title("◑ 网站首页"), stable_title("✳ 网站首页"));
        assert_eq!(stable_title("· Fix bug"), "Fix bug");
        assert_ne!(stable_title("◑ 任务 A"), stable_title("◑ 任务 B"));
        assert_eq!(stable_title("zsh"), "zsh");
    }

    #[test]
    fn interrupt_and_navigation_are_not_mixed_up() {
        assert_eq!(key_event(Key::Interrupt, App::Warp).unwrap(), (8, CTRL));
        assert_eq!(
            key_event(Key::NextTab, App::Terminal).unwrap(),
            (30, CMD | SHIFT)
        );
        assert!(key_event(Key::NextPane, App::Terminal).is_err());
    }
}
