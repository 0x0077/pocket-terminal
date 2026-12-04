use super::{Shared, document, element, recall, remember, show, text, textarea};
use crate::markdown;
use pocket_protocol::{ChatDelta, ChatItem};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
};
use wasm_bindgen::{JsCast, prelude::*};
use web_sys::{Element, HtmlElement};

const VIEW_KEY: &str = "pocket-terminal.view";

#[derive(Default)]
pub struct Chat {
    generation: Option<u64>,
    next: u64,
    available: bool,
    tools: HashMap<String, Tool>,
    tool_group: Option<Rc<RefCell<ToolGroup>>>,
    pending: VecDeque<(String, Element)>,
    pending_next: u64,
    ask: String,
    pub ask_cursor: usize,
    working: String,
    working_started: Option<f64>,
    working_second: Option<u64>,
    following: bool,
    scroll_pending: bool,
    smooth_next: bool,
    smooth_target: Option<i32>,
    saved_scroll: Option<i32>,
}

struct Tool {
    card: Element,
    group: Rc<RefCell<ToolGroup>>,
}

struct ToolGroup {
    root: Element,
    items: Element,
    label: Element,
    state: Element,
    total: usize,
    running: usize,
    failed: usize,
}

impl ToolGroup {
    fn new() -> Self {
        let root = node("details", "tool-group single running");
        let _ = root.set_attribute("open", "");
        let summary = node("summary", "tool-group-summary");
        let label = node("span", "tool-group-label");
        let state = node("span", "tool-group-state");
        let _ = summary.append_child(&labelled("span", "tool-group-icon", "◇"));
        let _ = summary.append_child(&label);
        let _ = summary.append_child(&state);
        let items = node("div", "tool-group-items");
        let _ = root.append_child(&summary);
        let _ = root.append_child(&items);
        Self {
            root,
            items,
            label,
            state,
            total: 0,
            running: 0,
            failed: 0,
        }
    }

    fn update(&self) {
        let status = if self.failed > 0 {
            "failed"
        } else if self.running > 0 {
            "running"
        } else {
            "done"
        };
        let class = format!(
            "tool-group {status}{}",
            if self.total == 1 { " single" } else { "" }
        );
        if self.root.class_name() != class {
            self.root.set_class_name(&class);
        }
        let label = format!("已执行 {} 个操作", self.total - self.running);
        if self.label.text_content().as_deref() != Some(&label) {
            self.label.set_text_content(Some(&label));
        }
        let status = if self.failed > 0 {
            "有操作失败"
        } else if self.running > 0 {
            "进行中"
        } else {
            "已完成"
        };
        if self.state.text_content().as_deref() != Some(status) {
            self.state.set_text_content(Some(status));
        }
    }
}

impl Chat {
    pub fn cursor(&self) -> Option<(u64, u64)> {
        Some((self.generation?, self.next))
    }
}

pub fn visible(state: &Shared) -> bool {
    state.borrow().live.chat.available && recall(VIEW_KEY).as_deref() != Some("terminal")
}

pub fn clear(state: &Shared) {
    state.borrow_mut().live.chat = Chat::default();
    element("chat").set_text_content(None);
    element("chat-pending").set_text_content(None);
    element("ask").set_text_content(None);
    show("ask", false);
    show("working", false);
    show("chat-new-messages", false);
    apply_view(state);
}

pub fn toggle(state: &Shared) {
    let terminal = visible(state);
    if terminal {
        let position = element("chat-scroll").scroll_top();
        let mut state = state.borrow_mut();
        state.live.chat.saved_scroll = Some(position);
        state.live.chat.smooth_target = None;
    }
    remember(VIEW_KEY, terminal.then_some("terminal"));
    apply_view(state);
}

pub fn apply_view(state: &Shared) {
    let (available, title) = {
        let s = state.borrow();
        let title = s.selected.as_ref().map(|session| session.title.clone());
        (s.live.chat.available, title)
    };
    let on = visible(state);
    let was_on = element("app").get_attribute("data-mode").as_deref() == Some("chat");
    if let Some(title) = title {
        text("terminal-title", if on { "Claude Code" } else { &title });
    }
    let _ = element("app").set_attribute("data-mode", if on { "chat" } else { "terminal" });
    show("chat-scroll", on);
    show("output-scroll", !on);
    show("view-toggle", available);
    show("send-enter-toggle", !on);
    text("view-toggle", if on { "终端" } else { "聊天" });
    let _ = textarea().set_attribute(
        "placeholder",
        if on {
            "给 Claude 发消息…"
        } else {
            "输入命令或回复…"
        },
    );
    if on {
        if !was_on && state.borrow().live.chat.saved_scroll.is_some() {
            restore_scroll(state);
        } else {
            viewport_changed(state);
        }
    } else {
        show("ask", false);
        show("working", false);
        let mut s = state.borrow_mut();
        s.live.chat.ask.clear();
        s.live.chat.working.clear();
        s.live.chat.working_started = None;
        s.live.chat.working_second = None;
    }
}

fn restore_scroll(state: &Shared) {
    let (position, generation) = {
        let mut state = state.borrow_mut();
        state.live.chat.following = false;
        (
            state.live.chat.saved_scroll.unwrap_or_default(),
            state.generation,
        )
    };
    let state = state.clone();
    let callback = Closure::once_into_js(move || {
        if state.borrow().generation != generation || !visible(&state) {
            return;
        }
        let scroller = element("chat-scroll");
        let bottom = (scroller.scroll_height() - scroller.client_height()).max(0);
        let position = position.min(bottom);
        state.borrow_mut().live.chat.following = bottom - position < 80;
        scroller.set_scroll_top(position);
    });
    let _ = web_sys::window()
        .unwrap()
        .request_animation_frame(callback.unchecked_ref());
}

fn schedule_follow(state: &Shared) {
    let generation = {
        let mut state = state.borrow_mut();
        let chat = &mut state.live.chat;
        if !chat.following || chat.scroll_pending || chat.smooth_target.is_some() {
            return;
        }
        chat.scroll_pending = true;
        state.generation
    };
    let state = state.clone();
    let callback = Closure::once_into_js(move || {
        let (following, smooth) = {
            let mut state = state.borrow_mut();
            if state.generation != generation {
                return;
            }
            let chat = &mut state.live.chat;
            chat.scroll_pending = false;
            (chat.following, std::mem::take(&mut chat.smooth_next))
        };
        if following && visible(&state) {
            let scroller = element("chat-scroll");
            let bottom = (scroller.scroll_height() - scroller.client_height()).max(0);
            if (scroller.scroll_top() - bottom).abs() > 1 {
                let reduced = web_sys::window()
                    .unwrap()
                    .match_media("(prefers-reduced-motion: reduce)")
                    .ok()
                    .flatten()
                    .is_some_and(|query| query.matches());
                if smooth && !reduced {
                    state.borrow_mut().live.chat.smooth_target = Some(bottom);
                    let options = web_sys::ScrollToOptions::new();
                    options.set_top(f64::from(bottom));
                    options.set_behavior(web_sys::ScrollBehavior::Smooth);
                    scroller.scroll_to_with_scroll_to_options(&options);
                } else {
                    scroller.set_scroll_top(bottom);
                }
            }
        }
    });
    let _ = web_sys::window()
        .unwrap()
        .request_animation_frame(callback.unchecked_ref());
}

pub fn jump_to_latest(state: &Shared) {
    {
        let mut state = state.borrow_mut();
        state.live.chat.following = true;
        state.live.chat.smooth_target = None;
        state.live.chat.smooth_next = true;
    }
    show("chat-new-messages", false);
    schedule_follow(state);
}

pub fn on_scroll(state: &Shared) {
    if !visible(state) {
        return;
    }
    let scroller = element("chat-scroll");
    let position = scroller.scroll_top();
    let following = scroller.scroll_height() - position - scroller.client_height() < 80;
    let completed = {
        let mut state = state.borrow_mut();
        let chat = &mut state.live.chat;
        if chat
            .smooth_target
            .is_some_and(|target| (position - target).abs() > 1)
        {
            return;
        }
        let completed = chat.smooth_target.take().is_some();
        chat.following = following || completed;
        chat.saved_scroll = Some(position);
        completed
    };
    if following || completed {
        show("chat-new-messages", false);
    }
    if completed && !following {
        schedule_follow(state);
    }
}

pub fn user_scroll_intent(state: &Shared) {
    let cancel = {
        let mut state = state.borrow_mut();
        state.live.chat.smooth_next = false;
        state.live.chat.following = false;
        state.live.chat.smooth_target.take().is_some()
    };
    if cancel {
        let scroller = element("chat-scroll");
        let position = scroller.scroll_top();
        let options = web_sys::ScrollToOptions::new();
        options.set_top(f64::from(position));
        options.set_behavior(web_sys::ScrollBehavior::Instant);
        scroller.scroll_to_with_scroll_to_options(&options);
    }
}

pub fn scroll_finished(state: &Shared) {
    let follow = state.borrow_mut().live.chat.smooth_target.take().is_some();
    if follow {
        schedule_follow(state);
    }
}

pub fn viewport_changed(state: &Shared) {
    schedule_follow(state);
}

pub fn inspect_tool(state: &Shared, summary: &Element) {
    if let Some(group) = summary.closest(".tool-group").ok().flatten() {
        let _ = group.set_attribute("data-user-toggle", "");
        state.borrow_mut().live.chat.following = false;
    }
}

fn node(tag: &str, class: &str) -> Element {
    let element = document().create_element(tag).unwrap();
    element.set_class_name(class);
    element
}

fn labelled(tag: &str, class: &str, value: &str) -> Element {
    let element = node(tag, class);
    element.set_text_content(Some(value));
    element
}

fn user_bubble(value: &str, class: &str) -> Element {
    let row = node("div", class);
    let _ = row.append_child(&labelled("div", "bubble", value));
    row
}

fn tool_label(name: &str) -> (&'static str, String) {
    let (icon, label) = match name {
        "Bash" => ("$", "运行命令"),
        "Read" => ("◱", "读取"),
        "Edit" | "MultiEdit" => ("✎", "编辑"),
        "Write" => ("✎", "写入"),
        "NotebookEdit" => ("✎", "编辑笔记本"),
        "Grep" => ("⌕", "搜索内容"),
        "Glob" => ("⌕", "查找文件"),
        "WebFetch" => ("◎", "打开网页"),
        "WebSearch" => ("◎", "搜索网页"),
        "Agent" => ("◇", "子任务"),
        "TodoWrite" => ("☰", "任务清单"),
        _ => ("•", ""),
    };
    (
        icon,
        if label.is_empty() {
            name.to_owned()
        } else {
            label.to_owned()
        },
    )
}

pub fn apply(state: &Shared, delta: ChatDelta) {
    let (pinned, animate) = {
        let mut state = state.borrow_mut();
        let chat = &mut state.live.chat;
        if chat.available
            && !delta.reset
            && chat.generation == Some(delta.generation)
            && delta.items.is_empty()
        {
            chat.next = delta.start;
            return;
        }
        (
            !chat.available || chat.following,
            chat.available && !delta.reset && chat.generation == Some(delta.generation),
        )
    };
    let list = element("chat");
    let changed = !delta.items.is_empty();
    let first = {
        let mut s = state.borrow_mut();
        let chat = &mut s.live.chat;
        if delta.reset || chat.generation != Some(delta.generation) {
            list.set_text_content(None);
            chat.tools.clear();
            chat.tool_group = None;
        }
        chat.generation = Some(delta.generation);
        chat.next = delta.start + delta.items.len() as u64;
        let first = !chat.available;
        chat.available = true;
        let fragment = document().create_document_fragment();
        for item in delta.items {
            match item {
                ChatItem::User { text } => {
                    chat.tool_group = None;
                    let matched = chat
                        .pending
                        .iter()
                        .position(|(sent, _)| sent.trim() == text.trim())
                        .or((!chat.pending.is_empty()).then_some(0));
                    let bubble = if let Some((_, bubble)) =
                        matched.and_then(|index| chat.pending.remove(index))
                    {
                        let _ = bubble.class_list().remove_2("pending", "failed");
                        let _ = bubble.remove_attribute("data-pending");
                        if let Some(content) = bubble.query_selector(".bubble").ok().flatten()
                            && content.text_content().as_deref() != Some(&text)
                        {
                            content.set_text_content(Some(&text));
                        }
                        if let Ok(nodes) =
                            bubble.query_selector_all(".message-status, .retry-message")
                        {
                            for index in 0..nodes.length() {
                                if let Some(node) = nodes
                                    .item(index)
                                    .and_then(|node| node.dyn_into::<Element>().ok())
                                {
                                    node.remove();
                                }
                            }
                        }
                        bubble
                    } else {
                        user_bubble(
                            &text,
                            if animate {
                                "msg user message-enter"
                            } else {
                                "msg user"
                            },
                        )
                    };
                    let _ = fragment.append_child(&bubble);
                }
                ChatItem::Assistant { text } => {
                    chat.tool_group = None;
                    let row = node(
                        "div",
                        if animate {
                            "msg assistant message-enter"
                        } else {
                            "msg assistant"
                        },
                    );
                    let _ = row.append_child(&markdown::render(&text));
                    let _ = fragment.append_child(&row);
                }
                ChatItem::Tool { id, name, detail } => {
                    let group = match &chat.tool_group {
                        Some(group) => group.clone(),
                        None => {
                            let group = Rc::new(RefCell::new(ToolGroup::new()));
                            let _ = fragment.append_child(&group.borrow().root);
                            chat.tool_group = Some(group.clone());
                            group
                        }
                    };
                    let card = node("details", "tool running");
                    let summary = node("summary", "");
                    let (icon, label) = tool_label(&name);
                    let _ = summary.append_child(&labelled("span", "tool-icon", icon));
                    let _ = summary.append_child(&labelled("span", "tool-name", &label));
                    let _ = summary.append_child(&labelled("span", "tool-detail", &detail));
                    let _ = summary.append_child(&labelled("span", "tool-state", "进行中"));
                    let _ = card.append_child(&summary);
                    {
                        let mut group = group.borrow_mut();
                        group.total += 1;
                        group.running += 1;
                        let _ = group.items.append_child(&card);
                        if group.total == 2
                            && group.failed == 0
                            && !group.root.has_attribute("data-user-toggle")
                        {
                            let _ = group.root.remove_attribute("open");
                        }
                        group.update();
                    }
                    chat.tools.insert(id, Tool { card, group });
                }
                ChatItem::Result { id, error, text } => {
                    if let Some(Tool { card, group }) = chat.tools.remove(&id) {
                        card.set_class_name(if error { "tool failed" } else { "tool done" });
                        if let Some(status) = card.query_selector(".tool-state").ok().flatten() {
                            status.set_text_content(Some(if error { "失败" } else { "完成" }));
                        }
                        if !text.is_empty() {
                            let _ = card.append_child(&labelled("pre", "tool-output", &text));
                        }
                        if error {
                            let _ = card.set_attribute("open", "");
                            let _ = group.borrow().root.set_attribute("open", "");
                        }
                        let mut group = group.borrow_mut();
                        group.running -= 1;
                        group.failed += usize::from(error);
                        group.update();
                    }
                }
            }
        }
        let _ = list.append_child(&fragment);
        show(
            "chat-empty",
            list.child_element_count() == 0 && chat.pending.is_empty(),
        );
        first
    };
    if first {
        state.borrow_mut().live.chat.following = true;
        apply_view(state);
    }
    if pinned {
        schedule_follow(state);
    } else if changed {
        show("chat-new-messages", true);
    }
}

pub fn add_pending(state: &Shared, value: &str) {
    let bubble = user_bubble(value, "msg user pending message-enter");
    let _ = bubble.append_child(&labelled("span", "message-status", "等待确认"));
    let _ = element("chat-pending").append_child(&bubble);
    {
        let mut s = state.borrow_mut();
        let chat = &mut s.live.chat;
        if let Some(index) = chat
            .pending
            .iter()
            .position(|(sent, row)| sent == value && row.class_list().contains("failed"))
            && let Some((_, previous)) = chat.pending.remove(index)
        {
            previous.remove();
        }
        let _ = bubble.set_attribute("data-pending", &chat.pending_next.to_string());
        chat.pending_next += 1;
        chat.pending.push_back((value.to_owned(), bubble));
    }
    show("chat-empty", false);
    {
        let mut state = state.borrow_mut();
        state.live.chat.following = true;
        state.live.chat.smooth_next = false;
        state.live.chat.smooth_target = None;
    }
    show("chat-new-messages", false);
    schedule_follow(state);
}

pub fn fail_pending(state: &Shared, value: &str) {
    let s = state.borrow();
    if let Some((_, bubble)) = s
        .live
        .chat
        .pending
        .iter()
        .find(|(sent, row)| sent == value && row.class_list().contains("pending"))
    {
        bubble.set_class_name("msg user failed");
        if let Some(status) = bubble.query_selector(".message-status").ok().flatten() {
            status.set_text_content(Some("发送失败"));
        }
        let retry = labelled("button", "retry-message", "重试");
        let _ = retry.set_attribute("type", "button");
        let _ = retry.set_attribute(
            "data-retry",
            &bubble.get_attribute("data-pending").unwrap_or_default(),
        );
        let _ = bubble.append_child(&retry);
    }
}

pub fn retry_text(state: &Shared, id: &str) -> Option<String> {
    state
        .borrow()
        .live
        .chat
        .pending
        .iter()
        .find(|(_, row)| {
            row.class_list().contains("failed")
                && row.get_attribute("data-pending").as_deref() == Some(id)
        })
        .map(|(value, _)| value.clone())
}

struct Ask {
    context: Vec<String>,
    command: Vec<usize>,
    options: Vec<String>,
    cursor: usize,
}

fn indent(row: &str) -> usize {
    row.len() - row.trim_start_matches(' ').len()
}

fn is_rule(row: &str) -> bool {
    row.trim_start()
        .starts_with(['─', '━', '╌', '╭', '╰', '┌', '└'])
}

fn numbered(option: &str) -> bool {
    let digits = option.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && option[digits..].starts_with(". ")
}

// Claude Code draws every choice as a list with a ❯ cursor; reading it keeps the phone in step with any prompt.
fn find_menu(rows: &[String]) -> Option<Ask> {
    for (at, row) in rows.iter().enumerate().rev() {
        let body = row.trim_start_matches(' ');
        let Some(label) = body.strip_prefix('❯') else {
            continue;
        };
        let column = indent(row) + 2;
        let option_at = |index: usize| {
            rows.get(index)
                .filter(|row| indent(row) == column && !row.trim().is_empty() && !is_rule(row))
        };
        let mut first = at;
        while first > 0 && option_at(first - 1).is_some() {
            first -= 1;
        }
        let mut options: Vec<String> = Vec::new();
        let mut cursor = 0;
        let mut index = first;
        while index < rows.len() {
            let row = &rows[index];
            if index == at {
                cursor = options.len();
                options.push(label.trim().to_owned());
            } else if option_at(index).is_some() {
                options.push(row.trim().to_owned());
            } else if index > at && indent(row) > column && !options.is_empty() {
                let last = options.last_mut().unwrap();
                last.push(' ');
                last.push_str(row.trim());
            } else if index > at {
                break;
            }
            index += 1;
        }
        let footer = rows[index.min(rows.len())..].iter().take(3).any(|row| {
            ["Esc to", "Enter to", "to cancel", "to confirm", "to select"]
                .iter()
                .any(|hint| row.contains(hint))
        });
        if options.len() < 2 || !(footer || options.iter().all(|option| numbered(option))) {
            continue;
        }
        let mut context = Vec::new();
        let mut indented = Vec::new();
        let mut blanks = 0;
        for row in rows[..first].iter().rev() {
            let line = row.trim().trim_matches('│').trim();
            if row.trim_start().starts_with(['─', '━', '╭', '┌']) || context.len() == 6 {
                break;
            }
            if is_rule(row) || line.starts_with("Tip:") {
                continue;
            }
            if line.is_empty() {
                blanks += 1;
                if blanks == 2 && !context.is_empty() {
                    break;
                }
                continue;
            }
            blanks = 0;
            context.push(line.to_owned());
            indented.push(indent(row) >= 3);
        }
        context.reverse();
        indented.reverse();
        let command = command_lines(&context, &indented);
        return Some(Ask {
            context,
            command,
            options,
            cursor,
        });
    }
    None
}

fn command_lines(context: &[String], indented: &[bool]) -> Vec<usize> {
    let Some(header) = context
        .iter()
        .position(|line| matches!(line.as_str(), "Bash command" | "Shell command"))
    else {
        return Vec::new();
    };
    let end = context.len().saturating_sub(1);
    let mut lines: Vec<usize> = (header + 1..end)
        .filter(|&index| indented.get(index) == Some(&true))
        .collect();
    if lines.is_empty() && end > header + 1 {
        lines.push(end - 1);
    }
    lines
}

fn denial(option: &str) -> bool {
    let option = if numbered(option) {
        option.split_once(". ").map_or(option, |(_, body)| body)
    } else {
        option
    };
    let lower = option.trim().to_lowercase();
    ["no", "cancel", "deny", "don't allow", "do not allow"]
        .iter()
        .any(|word| {
            lower
                .strip_prefix(word)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', ',', '.', '，']))
        })
        || ["拒绝", "取消", "不允许", "否"]
            .iter()
            .any(|word| lower.starts_with(word))
}

pub fn choose(state: &Shared, choice: usize) -> bool {
    let container = element("ask");
    if !visible(state) || container.has_attribute("data-busy") {
        return false;
    }
    let Some(button) = container
        .query_selector(&format!("[data-ask=\"{choice}\"]"))
        .ok()
        .flatten()
    else {
        return false;
    };
    let _ = container.set_attribute("data-busy", "");
    let _ = button.class_list().add_1("selected");
    if let Ok(buttons) = container.query_selector_all("[data-ask]") {
        for index in 0..buttons.length() {
            if let Some(button) = buttons
                .item(index)
                .and_then(|node| node.dyn_into::<Element>().ok())
            {
                let _ = button.set_attribute("disabled", "");
            }
        }
    }
    if let Some(status) = container.query_selector(".ask-status").ok().flatten() {
        status.set_text_content(Some("已选择，正在确认…"));
        let _ = status.remove_attribute("hidden");
    }
    true
}

fn working_label(value: &str) -> &str {
    let value = value.split(" (").next().unwrap_or(value);
    if value
        .chars()
        .any(|character| ('\u{4e00}'..='\u{9fff}').contains(&character))
    {
        value
    } else {
        "正在处理…"
    }
}

pub fn tick(state: &Shared) {
    if document().hidden() || !visible(state) {
        return;
    }
    let elapsed = {
        let mut s = state.borrow_mut();
        let chat = &mut s.live.chat;
        let Some(started) = chat.working_started else {
            return;
        };
        let elapsed = ((super::now_ms() - started).max(0.0) / 1000.0) as u64;
        if chat.working_second == Some(elapsed) {
            return;
        }
        chat.working_second = Some(elapsed);
        elapsed
    };
    text(
        "working-time",
        &format!("{}:{:02}", elapsed / 60, elapsed % 60),
    );
}

fn working_line(rows: &[String]) -> Option<String> {
    if !rows
        .iter()
        .any(|row| row.to_lowercase().contains("esc to interrupt"))
    {
        return None;
    }
    let spinner = rows.iter().find_map(|row| {
        let row = row.trim();
        let mut chars = row.chars();
        let glyph = chars.next()?;
        let rest = chars.as_str();
        (!glyph.is_alphanumeric() && !is_rule(row) && rest.starts_with(' ') && rest.contains('…'))
            .then(|| rest.trim().to_owned())
    });
    Some(spinner.unwrap_or_else(|| "Claude 正在工作…".into()))
}

pub fn inspect(state: &Shared, rows: &[String]) {
    let working = working_line(rows).unwrap_or_default();
    let ask = find_menu(rows);
    let signature = ask
        .as_ref()
        .map(|ask| format!("{:?}{:?}", ask.context, ask.options))
        .unwrap_or_default();
    let mut s = state.borrow_mut();
    let chat = &mut s.live.chat;
    let cursor = ask.as_ref().map_or(0, |ask| ask.cursor);
    let cursor_changed = chat.ask_cursor != cursor;
    let working_changed = chat.working != working;
    let layout_changed = chat.ask != signature
        || chat.working.is_empty() != working.is_empty()
        || working_label(&chat.working) != working_label(&working);
    chat.ask_cursor = cursor;
    if working_changed {
        if chat.working.is_empty() && !working.is_empty() {
            chat.working_started = Some(super::now_ms());
            chat.working_second = None;
        } else if working.is_empty() {
            chat.working_started = None;
            chat.working_second = None;
        }
        text("working-text", working_label(&working));
        show("working", !working.is_empty());
        chat.working = working;
    }
    if chat.ask != signature {
        chat.ask = signature;
        let container = element("ask");
        if let Some(ask) = ask {
            container.set_text_content(None);
            let _ = container.remove_attribute("data-busy");
            let (question, context) = ask.context.split_last().unzip();
            for (index, line) in context.unwrap_or_default().iter().enumerate() {
                if !ask.command.contains(&index) {
                    let line = if matches!(line.as_str(), "Bash command" | "Shell command") {
                        "即将运行命令"
                    } else {
                        line
                    };
                    let _ = container.append_child(&labelled("p", "ask-context", line));
                }
            }
            if !ask.command.is_empty() {
                let command = ask
                    .command
                    .iter()
                    .filter_map(|&index| ask.context.get(index).map(String::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                let _ = container.append_child(&labelled("pre", "ask-command", &command));
            }
            if let Some(question) = question {
                let _ = container.append_child(&labelled("p", "ask-question", question));
            }
            let choices = node("div", "ask-options");
            for denied in [false, true] {
                for (index, option) in ask
                    .options
                    .iter()
                    .enumerate()
                    .filter(|(_, option)| denial(option) == denied)
                {
                    let button: HtmlElement =
                        labelled("button", "ask-option", option).unchecked_into();
                    let _ = button.set_attribute("type", "button");
                    let _ = button.set_attribute("data-ask", &index.to_string());
                    if index == ask.cursor {
                        let _ = button.class_list().add_1("current");
                    }
                    if denied {
                        let _ = button.class_list().add_1("deny");
                    }
                    let _ = choices.append_child(&button);
                }
            }
            let _ = container.append_child(&choices);
            let status = node("p", "ask-status");
            let _ = status.set_attribute("role", "status");
            let _ = status.set_attribute("hidden", "");
            let _ = container.append_child(&status);
            show("ask", true);
        } else {
            show("ask", false);
        }
    } else if cursor_changed
        && !element("ask").has_attribute("data-busy")
        && let Ok(buttons) = element("ask").query_selector_all("[data-ask]")
    {
        for index in 0..buttons.length() {
            if let Some(button) = buttons
                .item(index)
                .and_then(|node| node.dyn_into::<Element>().ok())
            {
                let current = button.get_attribute("data-ask").as_deref()
                    == Some(&chat.ask_cursor.to_string());
                let _ = button.class_list().toggle_with_force("current", current);
            }
        }
    }
    drop(s);
    if working_changed {
        tick(state);
    }
    if layout_changed {
        schedule_follow(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn permission_prompt_is_read_as_a_menu() {
        let screen = rows(
            "⏺ Bash(cargo test)\n────────────\n Bash command\n   cargo test\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again for cargo test\n      commands in this project\n   3. No, and tell Claude what to do differently (esc)\n",
        );
        let ask = find_menu(&screen).unwrap();
        assert_eq!(ask.cursor, 0);
        assert_eq!(ask.options.len(), 3);
        assert!(ask.options[1].ends_with("commands in this project"));
        assert_eq!(ask.context.last().unwrap(), "Do you want to proceed?");
        assert!(ask.context.contains(&"cargo test".to_owned()));
    }

    #[test]
    fn command_between_dashed_rules_stays_in_the_card() {
        let screen = rows(
            "────────────
 Bash command
 Tip: auto mode handles these prompts
 Write proof file
╌╌╌╌╌╌╌╌
   echo ok > proof.txt
╌╌╌╌╌╌╌╌
 Do you want to proceed?
 ❯ 1. Yes
   2. No
",
        );
        let ask = find_menu(&screen).unwrap();
        assert_eq!(
            ask.context,
            vec![
                "Bash command",
                "Write proof file",
                "echo ok > proof.txt",
                "Do you want to proceed?"
            ]
        );
    }

    #[test]
    fn trust_prompt_without_numbers_needs_a_hint_row() {
        let screen = rows(
            " Quick safety check: Is this a project you trust?\n\n ❯ No, exit\n   Yes, I trust this folder\n\n Enter to confirm · Esc to cancel\n",
        );
        let ask = find_menu(&screen).unwrap();
        assert_eq!(ask.options, vec!["No, exit", "Yes, I trust this folder"]);
        assert_eq!(ask.cursor, 0);
    }

    #[test]
    fn input_box_and_past_prompts_are_not_menus() {
        let screen = rows(
            "❯ Reply with PONG\n  and nothing else\n⏺ PONG\n────────────\n❯ \n────────────\n  ⏵⏵ auto mode on\n",
        );
        assert!(find_menu(&screen).is_none());
    }

    #[test]
    fn spinner_line_is_shown_while_working() {
        let screen = rows(
            "· Skedaddling… (2s · ↓ 31 tokens)\n────\n❯\n────\n  ⏵⏵ auto mode on · esc to interrupt\n",
        );
        assert_eq!(
            working_line(&screen).unwrap(),
            "Skedaddling… (2s · ↓ 31 tokens)"
        );
        assert!(working_line(&rows("❯ \n  ? for shortcuts\n")).is_none());
    }
}
