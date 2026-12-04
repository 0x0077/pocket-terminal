use super::{
    Failure, Shared, chat, document, element, exchange, failure, message, now_ms, status, textarea,
    update_controls,
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use pocket_protocol::{
    Ack, Action, ActionRequest, ApiError, App, Frame, HEARTBEAT, HISTORY_LINES, ResizeRequest,
    SocketAction, Term,
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    num::NonZeroU16,
};
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::spawn_local;
use web_sys::{CloseEvent, HtmlElement, MessageEvent, WebSocket};

struct Pending {
    id: u64,
    action: Action,
    sent_at: f64,
    first_at: f64,
}

#[derive(Default)]
pub struct Live {
    parser: Option<Term>,
    shown: (u64, u64),
    history_nodes: usize,
    rendered: Vec<u64>,
    next: Option<u64>,
    epoch: u64,
    running: bool,
    connected: bool,
    stream: u64,
    frame_pending: bool,
    exited: bool,
    fitted: bool,
    socket: Option<WebSocket>,
    socket_retry_at: f64,
    pub chat: chat::Chat,
    pending: Vec<Pending>,
    last_seen: f64,
    abandon: Option<js_sys::Function>,
}

pub fn hosted_selected(state: &Shared) -> bool {
    state
        .borrow()
        .selected
        .as_ref()
        .is_some_and(|session| session.app == App::Hosted)
}

pub fn idle(state: &Shared) -> bool {
    let s = state.borrow();
    !s.live.running && !s.live.exited
}

pub fn stop(state: &Shared) {
    {
        let mut s = state.borrow_mut();
        s.live.stream += 1;
        s.live.running = false;
        if let Some(socket) = s.live.socket.take() {
            let _ = socket.close();
        }
        s.live.parser = None;
        s.live.history_nodes = 0;
        s.live.next = None;
        s.live.rendered.clear();
        s.live.exited = false;
        s.live.fitted = false;
        s.live.pending.clear();
    }
    element("history").set_text_content(None);
    element("screen").set_text_content(None);
    chat::clear(state);
}

pub fn pause(state: &Shared) {
    let mut s = state.borrow_mut();
    if !s.live.running {
        return;
    }
    s.live.stream += 1;
    s.live.running = false;
    if let Some(socket) = s.live.socket.take() {
        let _ = socket.close();
    }
}

// A dead socket can stay "open" for minutes after the phone changes networks.
pub fn kick(state: &Shared) {
    let abandon = state.borrow_mut().live.abandon.take();
    if let Some(abandon) = abandon {
        let _ = abandon.call1(&JsValue::NULL, &JsValue::from(0));
    }
}

pub fn start(state: &Shared) {
    let (token, stream) = {
        let mut s = state.borrow_mut();
        if s.token.is_empty() {
            return;
        }
        s.live.stream += 1;
        s.live.running = true;
        s.live.connected = false;
        s.live.exited = false;
        s.live.fitted = false;
        (s.token.clone(), s.live.stream)
    };
    status("正在连接…", true);
    let state = state.clone();
    spawn_local(async move {
        let result = run(&state, &token, stream).await;
        if state.borrow().live.stream != stream {
            return;
        }
        state.borrow_mut().live.running = false;
        match result {
            Err(Failure::Unauthorized) => failure(&state, Failure::Unauthorized),
            _ if state.borrow().live.exited => status("程序已退出", true),
            _ => {
                status("网络中断 · 正在重连…", true);
                let retry = state.clone();
                let callback = Closure::once_into_js(move || {
                    if retry.borrow().live.stream == stream
                        && hosted_selected(&retry)
                        && !document().hidden()
                    {
                        start(&retry);
                    }
                });
                let _ = web_sys::window()
                    .unwrap()
                    .set_timeout_with_callback_and_timeout_and_arguments_0(
                        callback.unchecked_ref(),
                        800,
                    );
            }
        }
    });
}

// A transient failure must not leave a fast network on slow polling for the rest of the visit.
const SOCKET_RETRY: f64 = 30_000.0;
const SILENCE_LIMIT: f64 = 12_000.0;
const ACK_LIMIT: f64 = 4_000.0;
const GIVE_UP: f64 = 60_000.0;

enum Socket {
    Delivered,
    Unavailable,
    Unauthorized,
}

async fn run(state: &Shared, token: &str, stream: u64) -> Result<(), Failure> {
    if now_ms() >= state.borrow().live.socket_retry_at {
        match socket(state, token, stream).await {
            Socket::Delivered => return Ok(()),
            Socket::Unauthorized => return Err(Failure::Unauthorized),
            Socket::Unavailable => {
                state.borrow_mut().live.socket_retry_at = now_ms() + SOCKET_RETRY
            }
        }
    }
    flush_over_http(state, token).await?;
    poll(state, token, stream).await
}

fn resume_query(live: &Live) -> String {
    let mut query = Vec::new();
    if let Some(next) = live.next {
        query.push(format!("from={next}&epoch={}", live.epoch));
    }
    if let Some((generation, next)) = live.chat.cursor() {
        query.push(format!("chat={next}&chat_generation={generation}"));
    }
    if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    }
}

fn random_id() -> u64 {
    (js_sys::Math::random() * 9_007_199_254_740_991.0) as u64
}

fn give_up(state: &Shared, action: &Action) {
    if let Action::Text { text, .. } = action {
        chat::fail_pending(state, text);
        let composer = textarea();
        if composer.value().is_empty() {
            composer.set_value(text);
        }
    }
    message(
        state,
        "网络一直没有恢复，这条输入没有发出，已放回输入框。",
        true,
    );
}

fn expire(state: &Shared) {
    let expired: Vec<Pending> = {
        let mut s = state.borrow_mut();
        let now = now_ms();
        let (old, kept) = std::mem::take(&mut s.live.pending)
            .into_iter()
            .partition(|pending| now - pending.first_at > GIVE_UP);
        s.live.pending = kept;
        old
    };
    for pending in expired {
        give_up(state, &pending.action);
    }
}

async fn flush_over_http(state: &Shared, token: &str) -> Result<(), Failure> {
    expire(state);
    loop {
        let (body, id) = {
            let s = state.borrow();
            let Some(pending) = s.live.pending.first() else {
                return Ok(());
            };
            let title = s
                .selected
                .as_ref()
                .map(|session| session.title.clone())
                .unwrap_or_default();
            let body = serde_json::to_string(&ActionRequest {
                action: pending.action.clone(),
                expected_title: title,
                id: Some(pending.id),
            })
            .unwrap();
            (body, pending.id)
        };
        exchange("/api/sessions/hosted/actions", token, Some(body), None).await?;
        state
            .borrow_mut()
            .live
            .pending
            .retain(|pending| pending.id != id);
    }
}

async fn socket(state: &Shared, token: &str, stream: u64) -> Socket {
    let location = web_sys::window().unwrap().location();
    let (Ok(protocol), Ok(host)) = (location.protocol(), location.host()) else {
        return Socket::Unavailable;
    };
    let scheme = if protocol == "https:" { "wss" } else { "ws" };
    let query = resume_query(&state.borrow().live);
    let Ok(socket) = WebSocket::new(&format!("{scheme}://{host}/live{query}")) else {
        return Socket::Unavailable;
    };
    let delivered = std::rc::Rc::new(std::cell::Cell::new(false));
    let closed = js_sys::Promise::new(&mut |resolve, _| {
        let settle = resolve.clone();
        let on_close = Closure::once_into_js(move |event: CloseEvent| {
            let _ = settle.call1(&JsValue::NULL, &JsValue::from(event.code()));
        });
        socket.set_onclose(Some(on_close.unchecked_ref()));
        let mut s = state.borrow_mut();
        s.live.abandon = Some(resolve);
    });
    {
        let mut s = state.borrow_mut();
        s.live.socket = Some(socket.clone());
        s.live.last_seen = now_ms();
    }
    let token = token.to_owned();
    let opened = socket.clone();
    let resender = state.clone();
    let on_open = Closure::<dyn FnMut()>::new(move || {
        let _ = opened.send_with_str(&token);
        let mut s = resender.borrow_mut();
        let now = now_ms();
        for pending in &mut s.live.pending {
            let body = serde_json::to_string(&SocketAction {
                id: pending.id,
                action: pending.action.clone(),
            })
            .unwrap();
            let _ = opened.send_with_str(&body);
            pending.sent_at = now;
        }
    });
    socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    let receiver = state.clone();
    let seen = delivered.clone();
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        if receiver.borrow().live.stream != stream {
            return;
        }
        receiver.borrow_mut().live.last_seen = now_ms();
        let Some(raw) = event.data().as_string() else {
            return;
        };
        if raw == HEARTBEAT {
            return;
        }
        if let Ok(ack) = serde_json::from_str::<Ack>(&raw) {
            receiver
                .borrow_mut()
                .live
                .pending
                .retain(|pending| pending.id != ack.ack);
            if let Some(error) = ack.error {
                message(&receiver, &error, true);
            }
        } else if let Ok(frame) = serde_json::from_str::<Frame>(&raw) {
            seen.set(true);
            apply(&receiver, frame);
        } else if let Ok(error) = serde_json::from_str::<ApiError>(&raw) {
            message(&receiver, &error.error, true);
        }
    });
    socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    let guard = state.clone();
    let watched = socket.clone();
    let watchdog_seen = delivered.clone();
    let opened_at = now_ms();
    let watchdog = Closure::<dyn FnMut()>::new(move || {
        let now = now_ms();
        let (silent, stuck) = {
            let s = guard.borrow();
            if s.live.socket.as_ref() != Some(&watched) {
                return;
            }
            (
                now - s.live.last_seen > SILENCE_LIMIT,
                s.live
                    .pending
                    .iter()
                    .any(|pending| now - pending.sent_at > ACK_LIMIT),
            )
        };
        // Some proxies accept the upgrade but never relay a frame; long polling still works there.
        let never_delivered = !watchdog_seen.get() && now - opened_at > 5000.0;
        expire(&guard);
        if silent || stuck || never_delivered {
            let _ = watched.close();
            kick(&guard);
        }
    });
    let window = web_sys::window().unwrap();
    let interval = window
        .set_interval_with_callback_and_timeout_and_arguments_0(
            watchdog.as_ref().unchecked_ref(),
            1000,
        )
        .unwrap_or_default();
    let code = wasm_bindgen_futures::JsFuture::from(closed)
        .await
        .ok()
        .and_then(|code| code.as_f64())
        .unwrap_or_default();
    window.clear_interval_with_handle(interval);
    socket.set_onopen(None);
    socket.set_onmessage(None);
    socket.set_onclose(None);
    drop((on_open, on_message, watchdog));
    {
        let mut s = state.borrow_mut();
        if s.live.socket.as_ref() == Some(&socket) {
            s.live.socket = None;
            s.live.abandon = None;
        }
    }
    if code == 4401.0 {
        Socket::Unauthorized
    } else if delivered.get() {
        Socket::Delivered
    } else {
        Socket::Unavailable
    }
}

async fn poll(state: &Shared, token: &str, stream: u64) -> Result<(), Failure> {
    loop {
        let path = {
            let s = state.borrow();
            if s.live.stream != stream || document().hidden() || now_ms() >= s.live.socket_retry_at
            {
                return Ok(());
            }
            format!("/api/poll{}", resume_query(&s.live))
        };
        let raw = match exchange(&path, token, None, None).await? {
            Some((raw, _)) => raw,
            None => continue,
        };
        if state.borrow().live.stream != stream {
            return Ok(());
        }
        let frame: Frame = serde_json::from_str(&raw)
            .map_err(|_| Failure::Message("收到无法识别的实时数据，请检查电脑端版本。".into()))?;
        let exited = frame.exited;
        apply(state, frame);
        if exited {
            return Ok(());
        }
    }
}

fn apply(state: &Shared, mut frame: Frame) {
    let mut fit_now = false;
    let chat_delta = frame.chat.take();
    let first = {
        let mut s = state.borrow_mut();
        let first = !std::mem::replace(&mut s.live.connected, true);
        if let Some(reset) = &frame.reset {
            let mut term = Term::new(frame.rows, frame.cols);
            term.process(&BASE64.decode(reset).unwrap_or_default());
            term.restore_history(frame.history.take().unwrap_or_default());
            s.live.parser = Some(term);
            s.live.rendered.clear();
            s.snapshot_ready = true;
        }
        if first {
            fit_now = !std::mem::replace(&mut s.live.fitted, true);
        }
        if let (Some(data), Some(parser)) = (&frame.data, s.live.parser.as_mut()) {
            parser.process(&BASE64.decode(data).unwrap_or_default());
        }
        s.live.next = Some(frame.next);
        s.live.epoch = frame.epoch;
        if frame.exited {
            s.live.exited = true;
            s.snapshot_ready = false;
        }
        first
    };
    if let Some(delta) = chat_delta {
        chat::apply(state, delta);
    }
    if first || frame.exited {
        status(
            if frame.exited {
                "程序已退出"
            } else {
                "实时"
            },
            frame.exited,
        );
        update_controls(state);
    }
    schedule(state);
    if fit_now && !chat::visible(state) {
        fit(state);
    }
}

fn schedule(state: &Shared) {
    if std::mem::replace(&mut state.borrow_mut().live.frame_pending, true) {
        return;
    }
    let state = state.clone();
    let callback = Closure::once_into_js(move || {
        state.borrow_mut().live.frame_pending = false;
        render(&state);
    });
    let _ = web_sys::window()
        .unwrap()
        .request_animation_frame(callback.unchecked_ref());
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
struct Style {
    fg: u32,
    bg: u32,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    cursor: bool,
    wide: bool,
}

const INDEXED: u32 = 1 << 24;
const RGB: u32 = 2 << 24;

fn color_key(color: vt100::Color) -> u32 {
    match color {
        vt100::Color::Default => 0,
        vt100::Color::Idx(index) => INDEXED | u32::from(index),
        vt100::Color::Rgb(r, g, b) => RGB | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b),
    }
}

fn css_rgb(key: u32) -> String {
    let (r, g, b) = if key & RGB != 0 {
        ((key >> 16) & 0xff, (key >> 8) & 0xff, key & 0xff)
    } else {
        let index = key & 0xff;
        if index >= 232 {
            let level = 8 + 10 * (index - 232);
            (level, level, level)
        } else {
            let cube = index - 16;
            let level = |value: u32| if value == 0 { 0 } else { 55 + 40 * value };
            (level(cube / 36), level((cube / 6) % 6), level(cube % 6))
        }
    };
    format!("rgb({r},{g},{b})")
}

fn row_runs(
    screen: &vt100::Screen,
    row: u16,
    cols: u16,
    cursor: Option<u16>,
) -> Vec<(Style, String)> {
    let mut runs: Vec<(Style, String)> = Vec::new();
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else {
            break;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let style = Style {
            fg: color_key(cell.fgcolor()),
            bg: color_key(cell.bgcolor()),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
            cursor: cursor == Some(col),
            wide: cell.is_wide(),
        };
        let text = if cell.has_contents() {
            cell.contents()
        } else {
            " "
        };
        match runs.last_mut() {
            Some((last, run)) if *last == style => run.push_str(text),
            _ => runs.push((style, text.to_owned())),
        }
    }
    while let Some((style, run)) = runs.last_mut() {
        if style.bg != 0 || style.inverse || style.cursor {
            break;
        }
        let kept = run.trim_end_matches(' ').len();
        if kept > 0 {
            run.truncate(kept);
            break;
        }
        runs.pop();
    }
    runs
}

fn paint(span: &HtmlElement, style: &Style, run: &str) {
    let (fg, bg) = if style.inverse {
        (style.bg, style.fg)
    } else {
        (style.fg, style.bg)
    };
    let mut classes = Vec::new();
    for (enabled, class) in [
        (style.bold, "bold"),
        (style.dim, "dim"),
        (style.italic, "italic"),
        (style.underline, "under"),
        (style.cursor, "cursor"),
    ] {
        if enabled {
            classes.push(class.to_owned());
        }
    }
    if style.wide {
        // CJK glyphs are rarely exactly two cells wide; pinning the width keeps columns aligned.
        let _ = span
            .style()
            .set_property("width", &format!("{}ch", 2 * run.chars().count()));
        classes.push("wide".to_owned());
    }
    for (key, prefix, default_swap, property) in
        [(fg, "f", "fbg", "color"), (bg, "b", "bfg", "background")]
    {
        if key == 0 {
            if style.inverse {
                classes.push(default_swap.to_owned());
            }
        } else if key & INDEXED != 0 && key & 0xff < 16 {
            classes.push(format!("{prefix}{}", key & 0xff));
        } else {
            let _ = span.style().set_property(property, &css_rgb(key));
        }
    }
    span.set_class_name(&classes.join(" "));
}

pub fn schedule_render(state: &Shared) {
    state.borrow_mut().live.rendered.clear();
    schedule(state);
}

fn render(state: &Shared) {
    if chat::visible(state) {
        let rows: Vec<String> = {
            let s = state.borrow();
            let Some(parser) = s.live.parser.as_ref() else {
                return;
            };
            let screen = parser.screen();
            screen.rows(0, screen.size().1.get()).collect()
        };
        chat::inspect(state, &rows);
        return;
    }
    let mut s = state.borrow_mut();
    let Live {
        parser,
        rendered,
        shown,
        history_nodes,
        ..
    } = &mut s.live;
    let Some(parser) = parser.as_ref() else {
        return;
    };
    let screen = parser.screen();
    let (rows, cols) = (screen.size().0.get(), screen.size().1.get());
    let scroller = element("output-scroll");
    let pinned = scroller.scroll_height() - scroller.scroll_top() - scroller.client_height() < 40;
    render_history(parser, cols, shown, history_nodes);
    let container = element("screen");
    let lines = container.children();
    while lines.length() > u32::from(rows) {
        if let Some(last) = container.last_element_child() {
            last.remove();
        }
    }
    while lines.length() < u32::from(rows) {
        let _ = container.append_child(&document().create_element("div").unwrap());
    }
    rendered.resize(usize::from(rows), u64::MAX);
    let cursor = (!screen.hide_cursor()).then(|| screen.cursor_position());
    for row in 0..rows {
        let runs = row_runs(
            screen,
            row,
            cols,
            cursor.filter(|c| c.0 == row).map(|c| c.1),
        );
        let mut hasher = DefaultHasher::new();
        runs.hash(&mut hasher);
        let digest = hasher.finish();
        if rendered[usize::from(row)] == digest {
            continue;
        }
        rendered[usize::from(row)] = digest;
        let Some(line) = lines.item(u32::from(row)) else {
            continue;
        };
        line.set_text_content(None);
        for (style, run) in runs {
            let span: HtmlElement = document().create_element("span").unwrap().unchecked_into();
            paint(&span, &style, &run);
            span.set_text_content(Some(&run));
            let _ = line.append_child(&span);
        }
    }
    if pinned {
        scroller.set_scroll_top(scroller.scroll_height());
    }
}

fn render_history(term: &Term, cols: u16, shown: &mut (u64, u64), nodes: &mut usize) {
    let container = element("history");
    let (generation, added) = term.history_mark();
    let lines: Vec<&str> = term.history().collect();
    let first = added - lines.len() as u64;
    if shown.0 != generation {
        container.set_text_content(None);
        *nodes = 0;
        *shown = (generation, first);
    }
    let start = shown.1.max(first);
    if start < added {
        let mut scratch = vt100::Parser::new(
            NonZeroU16::new(1).unwrap(),
            NonZeroU16::new(cols.max(1)).unwrap(),
            0,
        );
        let fragment = document().create_document_fragment();
        for line in &lines[(start - first) as usize..] {
            scratch.process(b"\x1b[0m\x1b[H\x1b[2K");
            scratch.process(line.as_bytes());
            let div = document().create_element("div").unwrap();
            for (style, run) in row_runs(scratch.screen(), 0, cols, None) {
                let span: HtmlElement = document().create_element("span").unwrap().unchecked_into();
                paint(&span, &style, &run);
                span.set_text_content(Some(&run));
                let _ = div.append_child(&span);
            }
            let _ = fragment.append_child(&div);
            *nodes += 1;
        }
        let _ = container.append_child(&fragment);
        shown.1 = added;
    }
    while *nodes > HISTORY_LINES {
        let Some(oldest) = container.first_element_child() else {
            break;
        };
        oldest.remove();
        *nodes -= 1;
    }
}

pub fn send(state: &Shared, action: &Action) -> bool {
    let mut s = state.borrow_mut();
    let Some(socket) = s
        .live
        .socket
        .clone()
        .filter(|socket| socket.ready_state() == WebSocket::OPEN)
    else {
        return false;
    };
    let id = random_id();
    let body = serde_json::to_string(&SocketAction {
        id,
        action: action.clone(),
    })
    .unwrap();
    if socket.send_with_str(&body).is_err() {
        return false;
    }
    let now = now_ms();
    s.live.pending.push(Pending {
        id,
        action: action.clone(),
        sent_at: now,
        first_at: now,
    });
    true
}

fn wanted() -> Option<ResizeRequest> {
    let glyph = element("measure").get_bounding_client_rect();
    let area = element("output-scroll").get_bounding_client_rect();
    if glyph.width() <= 0.0 || glyph.height() <= 0.0 || area.width() <= 0.0 {
        return None;
    }
    Some(ResizeRequest {
        cols: ((area.width() - 24.0) / (glyph.width() / 10.0))
            .floor()
            .max(20.0) as u16,
        rows: ((area.height() - 20.0) / glyph.height()).floor().max(8.0) as u16,
    })
}

fn current(state: &Shared) -> Option<(u16, u16)> {
    let s = state.borrow();
    let (rows, cols) = s.live.parser.as_ref()?.screen().size();
    Some((rows.get(), cols.get()))
}

// Rows follow the on-screen keyboard, so only a width change is worth a redraw on the computer.
pub fn refit_if_narrowed(state: &Shared) {
    if let (Some(size), Some((_, cols))) = (wanted(), current(state))
        && size.cols != cols
    {
        fit(state);
    }
}

pub fn claim(state: &Shared) {
    if let (Some(size), Some(now)) = (wanted(), current(state))
        && now != (size.rows, size.cols)
    {
        fit(state);
    }
}

pub fn fit(state: &Shared) {
    let Some(size) = wanted() else {
        return;
    };
    if current(state) == Some((size.rows, size.cols)) {
        return;
    }
    let body = serde_json::to_string(&size).unwrap();
    {
        let s = state.borrow();
        if let Some(socket) = s
            .live
            .socket
            .as_ref()
            .filter(|socket| socket.ready_state() == WebSocket::OPEN)
            && socket.send_with_str(&body).is_ok()
        {
            return;
        }
    }
    let token = state.borrow().token.clone();
    let state = state.clone();
    spawn_local(async move {
        if let Err(error) = exchange("/api/resize", &token, Some(body), None).await {
            failure(&state, error);
        }
    });
}
