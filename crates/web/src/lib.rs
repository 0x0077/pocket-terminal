mod chat;
mod live;
mod markdown;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use pocket_protocol::{
    Action, ActionRequest, ActionResult, ApiError, App, Key, MAX_TEXT_BYTES, Session, Sessions,
    Snapshot, validate_text,
};
use serde::de::DeserializeOwned;
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    Document, Element, Event, HtmlButtonElement, HtmlElement, HtmlInputElement,
    HtmlTextAreaElement, Request, RequestCache, RequestInit, Response, Storage,
};

const TOKEN_KEY: &str = "pocket-terminal.token";
const SESSION_KEY: &str = "pocket-terminal.session";

fn storage() -> Option<Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}
fn remember(key: &str, value: Option<&str>) {
    if let Some(storage) = storage() {
        let _ = match value {
            Some(value) => storage.set_item(key, value),
            None => storage.remove_item(key),
        };
    }
}
fn recall(key: &str) -> Option<String> {
    storage()?.get_item(key).ok().flatten()
}

pub(crate) fn now_ms() -> f64 {
    js_sys::Date::now()
}

fn auto_refresh_interval(app: App) -> f64 {
    match app {
        App::Terminal => 1000.0,
        App::Warp => 3000.0,
        App::Hosted => f64::INFINITY,
    }
}

type Shared = Rc<RefCell<State>>;

#[derive(Default)]
struct State {
    token: String,
    sessions: Vec<Session>,
    selected: Option<Session>,
    snapshot_ready: bool,
    busy: bool,
    sending: bool,
    generation: u64,
    message_generation: u64,
    etag: Option<String>,
    last_read: f64,
    polling: bool,
    live: live::Live,
}

enum Failure {
    Unauthorized,
    Message(String),
}

fn parse_pairing_fragment(fragment: &str) -> Result<Option<&str>, ()> {
    if fragment.is_empty() {
        return Ok(None);
    }
    let token = fragment.strip_prefix("#pair=").ok_or(())?;
    if token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(Some(token))
    } else {
        Err(())
    }
}

enum ScannedPairing {
    None,
    Token(String),
    Invalid,
    CleanupFailed,
}

fn consume_pairing_fragment() -> ScannedPairing {
    let window = web_sys::window().unwrap();
    let location = window.location();
    let Ok(fragment) = location.hash() else {
        return ScannedPairing::CleanupFailed;
    };
    if fragment.is_empty() {
        return ScannedPairing::None;
    }
    let cleared = (|| -> Result<(), JsValue> {
        let clean_url = format!("{}{}", location.pathname()?, location.search()?);
        window
            .history()?
            .replace_state_with_url(&JsValue::NULL, "", Some(&clean_url))
    })();
    if cleared.is_err() {
        return ScannedPairing::CleanupFailed;
    }
    match parse_pairing_fragment(&fragment) {
        Ok(Some(token)) => ScannedPairing::Token(token.to_owned()),
        Ok(None) => ScannedPairing::None,
        Err(()) => ScannedPairing::Invalid,
    }
}

fn show_scan_status(value: &str, error: bool) {
    text("scan-status", value);
    element("scan-status").set_class_name(if error {
        "scan-status error"
    } else {
        "scan-status"
    });
    show("scan-status", !value.is_empty());
}

fn document() -> Document {
    web_sys::window().unwrap().document().unwrap()
}
fn element(id: &str) -> Element {
    document().get_element_by_id(id).unwrap()
}
fn input(id: &str) -> HtmlInputElement {
    element(id).unchecked_into()
}
fn textarea() -> HtmlTextAreaElement {
    element("command").unchecked_into()
}
fn text(id: &str, value: &str) {
    let node = element(id);
    if node.text_content().as_deref() != Some(value) {
        node.set_text_content(Some(value));
    }
}
fn show(id: &str, visible: bool) {
    let el = element(id);
    let animated = matches!(id, "ask" | "working" | "message" | "chat-new-messages");
    if visible {
        let _ = el.class_list().remove_1("is-leaving");
        if el.has_attribute("hidden") {
            let _ = el.remove_attribute("hidden");
        }
    } else if animated && !el.has_attribute("hidden") {
        if el.class_list().contains("is-leaving") {
            return;
        }
        let _ = el.class_list().add_1("is-leaving");
        let sequence = el
            .get_attribute("data-hide-sequence")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_default()
            .wrapping_add(1)
            .to_string();
        let _ = el.set_attribute("data-hide-sequence", &sequence);
        let callback = Closure::once_into_js(move || {
            if el.class_list().contains("is-leaving")
                && el.get_attribute("data-hide-sequence").as_deref() == Some(&sequence)
            {
                let _ = el.set_attribute("hidden", "");
                let _ = el.class_list().remove_1("is-leaving");
            }
        });
        let _ = web_sys::window()
            .unwrap()
            .set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), 220);
    } else if !visible && !el.has_attribute("hidden") {
        let _ = el.set_attribute("hidden", "");
    }
}
fn button_disabled(id: &str, disabled: bool) {
    let button: HtmlButtonElement = element(id).unchecked_into();
    if button.disabled() != disabled {
        button.set_disabled(disabled);
    }
}
fn bind(id: &str, event: &str, callback: impl FnMut(Event) + 'static) {
    let callback = Closure::<dyn FnMut(Event)>::new(callback);
    element(id)
        .add_event_listener_with_callback(event, callback.as_ref().unchecked_ref())
        .unwrap();
    callback.forget();
}
pub(crate) fn message(state: &Shared, value: &str, error: bool) {
    let generation = {
        let mut s = state.borrow_mut();
        s.message_generation += 1;
        s.message_generation
    };
    text("message", value);
    element("message").set_class_name(if error { "message error" } else { "message" });
    show("message", !value.is_empty());
    if error {
        fit_composer(&textarea());
        update_controls(state);
    }
    if !value.is_empty() {
        let state = state.clone();
        let callback = Closure::once_into_js(move || {
            if state.borrow().message_generation == generation {
                show("message", false);
            }
        });
        let _ = web_sys::window()
            .unwrap()
            .set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), 3000);
    }
}
fn status(value: &str, stale: bool) {
    text("snapshot-status", value);
    element("snapshot-status").set_class_name(if stale {
        "snapshot-status stale"
    } else {
        "snapshot-status"
    });
    let (state, label) = if value.contains("退出") {
        ("exited", "已退出")
    } else if value.contains("重连") || value.contains("网络中断") {
        ("reconnecting", "重连中")
    } else if value.contains("连接") || stale {
        ("connecting", "连接中")
    } else {
        ("live", "实时")
    };
    text("session-status", label);
    let _ = element("session-status").set_attribute("data-state", state);
}

fn pairing_loading(loading: bool) {
    show("pair-loading", loading);
    show("pair-form", !loading);
    show("pair-footer", !loading);
    let _ = element("pairing").set_attribute("aria-busy", if loading { "true" } else { "false" });
}

fn shortcuts(open: bool) {
    let _ = element("app").set_attribute("data-shortcuts", if open { "open" } else { "closed" });
    let _ =
        element("keys-toggle").set_attribute("aria-expanded", if open { "true" } else { "false" });
}

fn update_send_button(state: &Shared) {
    let state = state.borrow();
    button_disabled(
        "send",
        state.busy
            || !state.snapshot_ready
            || state.selected.is_none()
            || textarea().value().trim().is_empty(),
    );
}

fn update_controls(state: &Shared) {
    let s = state.borrow();
    let connected = !s.token.is_empty();
    button_disabled("connect", s.busy);
    text(
        "connect",
        if s.busy && !connected {
            "正在连接…"
        } else {
            "连接电脑"
        },
    );
    button_disabled("reload-sessions", s.busy);
    button_disabled("back", s.busy);
    button_disabled("refresh-output", s.busy || s.selected.is_none());
    let disable_actions = s.busy || !s.snapshot_ready || s.selected.is_none();
    update_send_button(state);
    let hosted_waiting = s
        .selected
        .as_ref()
        .is_some_and(|session| session.app == App::Hosted)
        && !s.snapshot_ready;
    textarea().set_disabled(s.sending || s.selected.is_none() || hosted_waiting);
    if let Ok(buttons) = document().query_selector_all("[data-ask], [data-example], [data-retry]") {
        for index in 0..buttons.length() {
            if let Some(button) = buttons.item(index) {
                let button: HtmlButtonElement = button.unchecked_into();
                let chosen =
                    button.has_attribute("data-ask") && element("ask").has_attribute("data-busy");
                button.set_disabled(disable_actions || chosen);
            }
        }
    }
    for selector in ["button[data-key]", "button[data-session]"] {
        if let Ok(nodes) = document().query_selector_all(selector) {
            for i in 0..nodes.length() {
                if let Some(node) = nodes.item(i) {
                    let button: HtmlButtonElement = node.unchecked_into();
                    let unsupported_pane = button
                        .get_attribute("data-key")
                        .is_some_and(|key| key.ends_with("_pane"))
                        && s.selected
                            .as_ref()
                            .is_some_and(|session| !session.app.supports_panes());
                    button.set_disabled(if selector.contains("data-key") {
                        disable_actions || unsupported_pane
                    } else {
                        s.busy
                    });
                    if unsupported_pane {
                        let _ = button.set_attribute("hidden", "");
                    } else {
                        let _ = button.remove_attribute("hidden");
                    }
                }
            }
        }
    }
}
fn render_sessions(state: &Shared) {
    let s = state.borrow();
    text("session-count", &s.sessions.len().to_string());
    let _ = element("app").set_attribute(
        "data-single-session",
        if matches!(s.sessions.as_slice(), [session] if session.app == App::Hosted) {
            "true"
        } else {
            "false"
        },
    );
    show("empty-sessions", s.sessions.is_empty());
    let list = element("session-list");
    list.set_text_content(None);
    for session in &s.sessions {
        let button = document().create_element("button").unwrap();
        let selected = s
            .selected
            .as_ref()
            .is_some_and(|current| current.id == session.id);
        button.set_class_name(if selected {
            "session-card selected"
        } else {
            "session-card"
        });
        button.set_attribute("type", "button").unwrap();
        button.set_attribute("data-session", &session.id).unwrap();
        button
            .set_attribute("aria-pressed", if selected { "true" } else { "false" })
            .unwrap();
        let symbol = document().create_element("span").unwrap();
        symbol.set_class_name("session-symbol");
        symbol.set_text_content(Some(if session.app == App::Hosted {
            "✻"
        } else {
            "›_"
        }));
        button.append_child(&symbol).unwrap();
        let copy = document().create_element("span").unwrap();
        copy.set_class_name("session-copy");
        for (class, value) in [
            ("session-title", session.title.as_str()),
            ("session-detail", session.app.name()),
        ] {
            let child = document().create_element("span").unwrap();
            child.set_class_name(class);
            child.set_text_content(Some(value));
            copy.append_child(&child).unwrap();
        }
        button.append_child(&copy).unwrap();
        let status = document().create_element("span").unwrap();
        status.set_class_name("session-state");
        let exited = selected
            && element("session-status")
                .get_attribute("data-state")
                .as_deref()
                == Some("exited");
        status.set_text_content(Some(if exited { "已退出" } else { "可连接" }));
        let _ = status.set_attribute("data-state", if exited { "exited" } else { "available" });
        button.append_child(&status).unwrap();
        list.append_child(&button).unwrap();
    }
}
fn render_selection(state: &Shared) {
    show_selection(state);
    chat::apply_view(state);
}
fn show_selection(state: &Shared) {
    let s = state.borrow();
    show("no-selection", s.selected.is_none());
    show("terminal-content", s.selected.is_some());
    let _ = element("app").set_attribute(
        "data-view",
        if s.selected.is_some() {
            "terminal"
        } else {
            "sessions"
        },
    );
    if let Some(session) = &s.selected {
        text("terminal-app", session.app.name());
        text("terminal-title", &session.title);
        element("terminal-title")
            .set_attribute("title", &session.title)
            .unwrap();
        show("warp-notice", session.app == App::Warp);
        let hosted = session.app == App::Hosted;
        let _ = element("app").set_attribute("data-hosted", if hosted { "true" } else { "false" });
        show("session-status", hosted);
        show("snapshot-status", !hosted);
        show("screen", hosted);
        show("history", hosted);
        show("output", !hosted);
        show("refresh-output", !hosted);
        show("output-toggles", !hosted);
        show("switch-row", !hosted);
    }
}
fn disconnect(state: &Shared) {
    live::stop(state);
    {
        let mut s = state.borrow_mut();
        s.token.clear();
        s.sessions.clear();
        s.selected = None;
        s.snapshot_ready = false;
        s.busy = false;
        s.sending = false;
        s.generation += 1;
        s.etag = None;
    }
    remember(TOKEN_KEY, None);
    remember(SESSION_KEY, None);
    input("token").set_value("");
    show_scan_status("", false);
    textarea().set_value("");
    input("auto-refresh").set_checked(false);
    text("output", "选择窗口后读取输出。");
    text("terminal-title", "");
    text("terminal-app", "");
    text("server-notice", "");
    show("server-notice", false);
    show("truncated", false);
    render_sessions(state);
    render_selection(state);
    show("pairing", true);
    pairing_loading(false);
    shortcuts(false);
    show("workspace", false);
    show("logout", false);
    show("pair-footer", true);
    text("connection", "未配对");
    element("connection").set_class_name("connection");
    element("app").set_attribute("data-view", "pair").unwrap();
    message(state, "", false);
    update_controls(state);
}
fn failure(state: &Shared, error: Failure) {
    match error {
        Failure::Unauthorized => {
            disconnect(state);
            message(state, "配对码无效或已经更换，请重新配对。", true);
        }
        Failure::Message(error) => message(state, &error, true),
    }
}
fn js_failure(_: JsValue) -> Failure {
    Failure::Message("连接失败或请求超时。请确认电脑保持在线、远程连接仍在运行，且手机网络可用。输入操作不会自动重发。".into())
}
async fn exchange(
    path: &str,
    token: &str,
    body: Option<String>,
    etag: Option<&str>,
) -> Result<Option<(String, Option<String>)>, Failure> {
    let options = RequestInit::new();
    options.set_method(if body.is_some() { "POST" } else { "GET" });
    // no-store keeps terminal text out of the cache and passes our 304s through.
    options.set_cache(RequestCache::NoStore);
    let controller = web_sys::AbortController::new().map_err(js_failure)?;
    options.set_signal(Some(&controller.signal()));
    if let Some(body) = &body {
        options.set_body(&JsValue::from_str(body));
    }
    let request = Request::new_with_str_and_init(path, &options).map_err(js_failure)?;
    let headers = request.headers();
    headers
        .set("Authorization", &format!("Bearer {token}"))
        .map_err(js_failure)?;
    if body.is_some() {
        headers
            .set("Content-Type", "application/json")
            .map_err(js_failure)?;
    }
    if let Some(etag) = etag {
        headers.set("If-None-Match", etag).map_err(js_failure)?;
    }
    let timer = Closure::<dyn FnMut()>::new(move || controller.abort());
    let window = web_sys::window().unwrap();
    let timeout = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            timer.as_ref().unchecked_ref(),
            20000,
        )
        .map_err(js_failure)?;
    let result = async {
        let response = JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(js_failure)?;
        let response: Response = response.dyn_into().map_err(js_failure)?;
        match response.status() {
            401 => return Err(Failure::Unauthorized),
            304 => return Ok(None),
            _ => {}
        }
        let tag = response.headers().get("ETag").ok().flatten();
        let raw = JsFuture::from(response.text().map_err(js_failure)?)
            .await
            .map_err(js_failure)?
            .as_string()
            .unwrap_or_default();
        if !response.ok() {
            let error = serde_json::from_str::<ApiError>(&raw)
                .map(|e| e.error)
                .unwrap_or_else(|_| {
                    format!("电脑返回错误（{}），请刷新后重试。", response.status())
                });
            return Err(Failure::Message(error));
        }
        Ok(Some((raw, tag)))
    }
    .await;
    window.clear_timeout_with_handle(timeout);
    result
}
fn decode<T: DeserializeOwned>(raw: &str) -> Result<T, Failure> {
    serde_json::from_str(raw)
        .map_err(|_| Failure::Message("收到无法识别的响应，请检查电脑端版本。".into()))
}
async fn request<T: DeserializeOwned>(
    path: &str,
    token: &str,
    body: Option<String>,
) -> Result<T, Failure> {
    match exchange(path, token, body, None).await? {
        Some((raw, _)) => decode(&raw),
        None => Err(Failure::Message(
            "电脑返回了意外的缓存响应，请重试。".into(),
        )),
    }
}
enum Read {
    Changed(Snapshot, Option<String>),
    Unchanged,
}
async fn read_snapshot(id: &str, token: &str, etag: Option<String>) -> Result<Read, Failure> {
    match exchange(&endpoint(id, "snapshot"), token, None, etag.as_deref()).await? {
        Some((raw, tag)) => Ok(Read::Changed(decode(&raw)?, tag)),
        None => Ok(Read::Unchanged),
    }
}
fn endpoint(id: &str, suffix: &str) -> String {
    format!(
        "/api/sessions/{}/{suffix}",
        js_sys::encode_uri_component(id).as_string().unwrap()
    )
}
fn begin(state: &Shared) -> Option<(String, u64)> {
    let pair = {
        let mut s = state.borrow_mut();
        if s.busy || s.token.is_empty() {
            return None;
        }
        s.busy = true;
        s.generation += 1;
        (s.token.clone(), s.generation)
    };
    update_controls(state);
    Some(pair)
}
fn active(state: &Shared, generation: u64) -> bool {
    state.borrow().generation == generation
}
fn finish(state: &Shared, generation: u64) {
    if active(state, generation) {
        {
            let mut s = state.borrow_mut();
            s.busy = false;
            s.sending = false;
            s.last_read = now_ms();
        }
        update_controls(state);
    }
}
fn show_read_time() {
    let date = js_sys::Date::new_0();
    status(
        &format!(
            "已更新 {:02}:{:02}:{:02}",
            date.get_hours(),
            date.get_minutes(),
            date.get_seconds()
        ),
        false,
    );
}
fn apply_read(state: &Shared, expected_id: &str, read: Read) -> Result<(), Failure> {
    match read {
        Read::Changed(snapshot, _) if snapshot.session.id != expected_id => Err(Failure::Message(
            "返回的窗口与所选窗口不一致，请刷新窗口列表。".into(),
        )),
        Read::Changed(snapshot, tag) => {
            state.borrow_mut().etag = tag;
            apply_snapshot(state, snapshot);
            Ok(())
        }
        Read::Unchanged => {
            state.borrow_mut().snapshot_ready = true;
            show_read_time();
            Ok(())
        }
    }
}
fn apply_snapshot(state: &Shared, snapshot: Snapshot) {
    let title_changed = {
        let mut s = state.borrow_mut();
        let mut changed = false;
        if let Some(session) = s
            .sessions
            .iter_mut()
            .find(|session| session.id == snapshot.session.id)
        {
            changed = session.title != snapshot.session.title;
            *session = snapshot.session.clone();
        }
        s.selected = Some(snapshot.session);
        s.snapshot_ready = true;
        changed
    };
    text(
        "output",
        if snapshot.text.is_empty() {
            "当前窗口没有可显示的输出。"
        } else {
            &snapshot.text
        },
    );
    show("truncated", snapshot.truncated);
    show_read_time();
    render_selection(state);
    if title_changed {
        render_sessions(state);
    }
    if input("follow").checked() {
        let output: HtmlElement = element("output-scroll").unchecked_into();
        output.set_scroll_top(output.scroll_height());
    }
}
fn poll(state: Shared) {
    let (session, token, generation, etag) = {
        let mut s = state.borrow_mut();
        if s.busy || s.polling || s.token.is_empty() {
            return;
        }
        let Some(session) = s.selected.clone() else {
            return;
        };
        s.polling = true;
        (session, s.token.clone(), s.generation, s.etag.clone())
    };
    spawn_local(async move {
        let result = read_snapshot(&session.id, &token, etag).await;
        state.borrow_mut().polling = false;
        if !active(&state, generation) {
            return;
        }
        state.borrow_mut().last_read = now_ms();
        if let Err(error) = result.and_then(|read| apply_read(&state, &session.id, read)) {
            input("auto-refresh").set_checked(false);
            status("自动刷新已停止 · 显示旧输出", true);
            failure(&state, error);
        }
    });
}
fn refresh(state: Shared, automatic: bool) {
    if automatic {
        return poll(state);
    }
    let Some(session) = state.borrow().selected.clone() else {
        return;
    };
    let Some((token, generation)) = begin(&state) else {
        return;
    };
    message(&state, "", false);
    let etag = {
        let mut s = state.borrow_mut();
        s.snapshot_ready = false;
        s.etag.clone()
    };
    status("正在读取…", true);
    spawn_local(async move {
        let result = read_snapshot(&session.id, &token, etag).await;
        if !active(&state, generation) {
            return;
        }
        match result.and_then(|read| apply_read(&state, &session.id, read)) {
            Ok(()) => {}
            Err(error) => {
                input("auto-refresh").set_checked(false);
                status("读取失败 · 显示旧输出", true);
                failure(&state, error);
            }
        }
        finish(&state, generation);
    });
}
fn refresh_sessions(state: Shared) {
    let Some((token, generation)) = begin(&state) else {
        return;
    };
    message(&state, "", false);
    spawn_local(async move {
        match request::<Sessions>("/api/sessions", &token, None).await {
            Ok(sessions) if active(&state, generation) => {
                {
                    let mut s = state.borrow_mut();
                    if let Some(current) = &s.selected
                        && !sessions
                            .sessions
                            .iter()
                            .any(|session| session.id == current.id)
                    {
                        s.selected = None;
                        s.snapshot_ready = false;
                        text("output", "窗口已关闭，请选择其他窗口。");
                        input("auto-refresh").set_checked(false);
                    }
                    s.sessions = sessions.sessions;
                }
                text(
                    "server-notice",
                    sessions.notice.as_deref().unwrap_or_default(),
                );
                show("server-notice", sessions.notice.is_some());
                render_sessions(&state);
                render_selection(&state);
            }
            Err(error) if active(&state, generation) => failure(&state, error),
            _ => {}
        }
        finish(&state, generation);
    });
}
fn send_action(state: Shared, action: Action) {
    let (session, ready) = {
        let s = state.borrow();
        (s.selected.clone(), s.snapshot_ready)
    };
    let Some(session) = session.filter(|_| ready) else {
        return;
    };
    let hosted = session.app == App::Hosted;
    if hosted {
        live::claim(&state);
    }
    if hosted && live::send(&state, &action) {
        if matches!(action, Action::Text { .. }) {
            textarea().set_value("");
        }
        return;
    }
    let Some((token, generation)) = begin(&state) else {
        return;
    };
    let etag = {
        let mut s = state.borrow_mut();
        s.snapshot_ready = hosted;
        s.sending = true;
        s.etag.clone()
    };
    message(&state, "", false);
    update_controls(&state);
    if !hosted {
        status("正在发送…", true);
    }
    let is_text = matches!(&action, Action::Text { .. });
    let body = serde_json::to_string(&ActionRequest {
        action,
        expected_title: session.title,
        id: None,
    })
    .unwrap();
    spawn_local(async move {
        let result =
            request::<ActionResult>(&endpoint(&session.id, "actions"), &token, Some(body)).await;
        if !active(&state, generation) {
            return;
        }
        match result {
            Ok(_) if hosted => {
                if is_text {
                    textarea().set_value("");
                }
            }
            Err(error) if hosted => failure(&state, error),
            Ok(result) => {
                if is_text {
                    textarea().set_value("");
                }
                message(&state, &result.message, false);
                status("已发送 · 正在读取…", true);
                let read = read_snapshot(&session.id, &token, etag).await;
                if !active(&state, generation) {
                    return;
                }
                match read.and_then(|read| apply_read(&state, &session.id, read)) {
                    Ok(()) => {}
                    Err(error) => {
                        input("auto-refresh").set_checked(false);
                        status("已发送 · 读取失败", true);
                        failure(&state, error);
                    }
                }
            }
            Err(error) => {
                input("auto-refresh").set_checked(false);
                status("发送未确认 · 请先读取输出", true);
                failure(&state, error);
            }
        }
        finish(&state, generation);
    });
}

fn apply_scanned_pairing(scanned_pairing: ScannedPairing) -> Result<Option<String>, ()> {
    match scanned_pairing {
        ScannedPairing::None => Ok(None),
        ScannedPairing::Token(token) => {
            show_scan_status("扫码成功，正在连接…", false);
            Ok(Some(token))
        }
        ScannedPairing::Invalid => {
            show_scan_status(
                "配对链接无效，请重新扫描电脑端的二维码，或手动输入配对码。",
                true,
            );
            Ok(None)
        }
        ScannedPairing::CleanupFailed => {
            show_scan_status("浏览器未能清理配对链接，请关闭此页面后重新扫码。", true);
            button_disabled("connect", true);
            Err(())
        }
    }
}

fn connect(state: &Shared, token: String, restored: bool) {
    if state.borrow().busy {
        return;
    }
    input("token").set_value("");
    pairing_loading(true);
    let generation = {
        let mut s = state.borrow_mut();
        s.busy = true;
        s.generation += 1;
        s.generation
    };
    update_controls(state);
    message(state, "", false);
    let state = state.clone();
    spawn_local(async move {
        let result = request::<Sessions>("/api/sessions", &token, None).await;
        if !active(&state, generation) {
            return;
        }
        match result {
            Ok(sessions) => {
                remember(TOKEN_KEY, Some(&token));
                show_scan_status("", false);
                let previous = recall(SESSION_KEY)
                    .and_then(|id| sessions.sessions.iter().find(|s| s.id == id).cloned())
                    .or_else(|| match sessions.sessions.as_slice() {
                        [only] if only.app == App::Hosted => Some(only.clone()),
                        _ => None,
                    });
                {
                    let mut s = state.borrow_mut();
                    s.token = token;
                    s.sessions = sessions.sessions;
                }
                show("pairing", false);
                show("workspace", true);
                show("logout", true);
                show("pair-footer", false);
                text("connection", "已连接");
                element("connection").set_class_name("connection connected");
                text(
                    "server-notice",
                    sessions.notice.as_deref().unwrap_or_default(),
                );
                show("server-notice", sessions.notice.is_some());
                render_sessions(&state);
                render_selection(&state);
                finish(&state, generation);
                if let Some(previous) = previous {
                    select_session(&state, previous);
                }
                return;
            }
            Err(Failure::Unauthorized) if restored => {
                disconnect(&state);
                show_scan_status("电脑端配对码已更换，请重新扫码。", true);
            }
            Err(error) => {
                pairing_loading(false);
                show_scan_status("暂时连不上电脑，请确认电脑在线后重试。", true);
                input("token").set_value(&token);
                failure(&state, error);
            }
        }
        finish(&state, generation);
    });
}

fn select_session(state: &Shared, selected: Session) {
    live::stop(state);
    remember(SESSION_KEY, Some(&selected.id));
    let hosted = selected.app == App::Hosted;
    {
        let mut s = state.borrow_mut();
        s.generation += 1;
        s.busy = false;
        s.selected = Some(selected);
        s.snapshot_ready = false;
        s.etag = None;
    }
    input("auto-refresh").set_checked(false);
    textarea().set_value("");
    shortcuts(false);
    text("output", "正在读取窗口输出…");
    show("truncated", false);
    render_selection(state);
    fit_composer(&textarea());
    render_sessions(state);
    if hosted {
        update_controls(state);
        live::start(state);
    } else {
        refresh(state.clone(), false);
    }
}

fn fit_composer(composer: &HtmlTextAreaElement) {
    let style = composer.style();
    let _ = style.set_property("height", "auto");
    let height = composer.scroll_height();
    let _ = style.set_property("height", &format!("{}px", height.min(160)));
}

fn update_viewport() {
    let window = web_sys::window().unwrap();
    let (height, top) = window
        .visual_viewport()
        .map(|viewport| (viewport.height(), viewport.offset_top()))
        .unwrap_or_else(|| {
            (
                window
                    .inner_height()
                    .ok()
                    .and_then(|value| value.as_f64())
                    .unwrap_or(0.0),
                0.0,
            )
        });
    let app = element("app");
    let compact = height <= 500.0;
    if app.has_attribute("data-compact") != compact {
        if compact {
            let _ = app.set_attribute("data-compact", "");
        } else {
            let _ = app.remove_attribute("data-compact");
        }
    }
    if let Some(root) = document()
        .document_element()
        .and_then(|root| root.dyn_into::<HtmlElement>().ok())
    {
        let style = root.style();
        for (name, value) in [("--viewport-height", height), ("--viewport-top", top)] {
            let value = format!("{value}px");
            if style.get_property_value(name).ok().as_deref() != Some(&value) {
                let _ = style.set_property(name, &value);
            }
        }
    }
}

fn bind_viewport(state: &Shared) {
    update_viewport();
    let timer = Rc::new(Cell::new(None));
    let settled = {
        let state = state.clone();
        let timer = timer.clone();
        Closure::<dyn FnMut()>::new(move || {
            timer.set(None);
            update_viewport();
            chat::viewport_changed(&state);
        })
    };
    let settled_callback: js_sys::Function =
        settled.as_ref().unchecked_ref::<js_sys::Function>().clone();
    let callback = Closure::<dyn FnMut(Event)>::new(move |_| {
        let window = web_sys::window().unwrap();
        if let Some(previous) = timer.take() {
            window.clear_timeout_with_handle(previous);
        }
        timer.set(
            window
                .set_timeout_with_callback_and_timeout_and_arguments_0(&settled_callback, 160)
                .ok(),
        );
    });
    let window = web_sys::window().unwrap();
    window
        .add_event_listener_with_callback("resize", callback.as_ref().unchecked_ref())
        .unwrap();
    if let Some(viewport) = window.visual_viewport() {
        viewport
            .add_event_listener_with_callback("resize", callback.as_ref().unchecked_ref())
            .unwrap();
    }
    settled.forget();
    callback.forget();
}

pub(crate) fn submit_message(state: &Shared, value: String) {
    if value.trim().is_empty() {
        return;
    }
    {
        let state = state.borrow();
        if state.busy || !state.snapshot_ready || state.selected.is_none() {
            return;
        }
    }
    if value.len() > MAX_TEXT_BYTES {
        message(state, "这条消息太长，请分成几次发送。", true);
        return;
    }
    if let Err(error) = validate_text(&value) {
        message(state, error, true);
        return;
    }
    let chatting = chat::visible(state);
    send_action(
        state.clone(),
        Action::Text {
            text: value.clone(),
            enter: chatting || input("send-enter").checked(),
        },
    );
    if chatting {
        chat::add_pending(state, &value);
    }
    fit_composer(&textarea());
    update_controls(state);
}

fn copy_code(state: &Shared, target: &Element) {
    let Some(code) = target
        .closest(".code-block")
        .ok()
        .flatten()
        .and_then(|block| block.query_selector("pre code").ok().flatten())
        .and_then(|code| code.text_content())
    else {
        return;
    };
    let promise = web_sys::window()
        .unwrap()
        .navigator()
        .clipboard()
        .write_text(&code);
    let state = state.clone();
    spawn_local(async move {
        let ok = JsFuture::from(promise).await.is_ok();
        message(
            &state,
            if ok {
                "代码已复制"
            } else {
                "无法访问剪贴板，请长按代码复制。"
            },
            !ok,
        );
    });
}

// Terminal menus read keys one at a time; a burst can be taken as a single unknown sequence.
fn press(state: &Shared, keys: Vec<Key>) {
    for (index, key) in keys.into_iter().enumerate() {
        let state = state.clone();
        let callback = Closure::once_into_js(move || send_action(state, Action::Key { key }));
        let _ = web_sys::window()
            .unwrap()
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                callback.unchecked_ref(),
                index as i32 * 90,
            );
    }
}

fn on_window(event: &str, callback: impl FnMut(Event) + 'static) {
    let callback = Closure::<dyn FnMut(Event)>::new(callback);
    web_sys::window()
        .unwrap()
        .add_event_listener_with_callback(event, callback.as_ref().unchecked_ref())
        .unwrap();
    callback.forget();
}

fn auto_refresh_due(state: &Shared) -> bool {
    let s = state.borrow();
    !document().hidden()
        && input("auto-refresh").checked()
        && !s.busy
        && !s.polling
        && s.selected
            .as_ref()
            .is_some_and(|session| now_ms() - s.last_read >= auto_refresh_interval(session.app))
}

#[wasm_bindgen(start)]
pub fn start() {
    let scanned_pairing = consume_pairing_fragment();
    let state = Shared::default();
    bind_viewport(&state);
    pairing_loading(false);
    shortcuts(false);
    let Ok(scanned) = apply_scanned_pairing(scanned_pairing) else {
        return;
    };
    {
        let state = state.clone();
        on_window("hashchange", move |_| {
            disconnect(&state);
            if let Ok(Some(token)) = apply_scanned_pairing(consume_pairing_fragment()) {
                connect(&state, token, false);
            }
        });
    }
    {
        let state = state.clone();
        bind("pair-form", "submit", move |event| {
            event.prevent_default();
            if element("connect")
                .unchecked_into::<HtmlButtonElement>()
                .disabled()
            {
                return;
            }
            let token = input("token").value().trim().to_owned();
            if !token.is_empty() {
                show_scan_status("", false);
                connect(&state, token, false);
            }
        });
    }
    {
        let state = state.clone();
        bind("logout", "click", move |_| disconnect(&state));
    }
    {
        let state = state.clone();
        bind("view-toggle", "click", move |_| {
            chat::toggle(&state);
            if !chat::visible(&state) {
                live::schedule_render(&state);
                let state = state.clone();
                let callback = Closure::once_into_js(move || live::fit(&state));
                let _ = web_sys::window()
                    .unwrap()
                    .set_timeout_with_callback_and_timeout_and_arguments_0(
                        callback.unchecked_ref(),
                        60,
                    );
            }
        });
    }
    {
        let state = state.clone();
        bind("ask", "click", move |event| {
            let Some(choice) = event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
                .and_then(|target| target.closest("[data-ask]").ok().flatten())
                .and_then(|button| button.get_attribute("data-ask"))
                .and_then(|index| index.parse::<usize>().ok())
            else {
                return;
            };
            if state.borrow().busy
                || !state.borrow().snapshot_ready
                || !chat::choose(&state, choice)
            {
                return;
            }
            let cursor = state.borrow().live.chat.ask_cursor;
            let step = if choice >= cursor { Key::Down } else { Key::Up };
            let mut keys = vec![step; choice.abs_diff(cursor)];
            keys.push(Key::Enter);
            let _ = element("ask").set_attribute("data-busy", "");
            press(&state, keys);
        });
    }
    {
        let state = state.clone();
        on_window("online", move |_| live::kick(&state));
    }
    {
        let composer = textarea();
        let grow = composer.clone();
        let input_state = state.clone();
        let pending = Rc::new(Cell::new(false));
        bind("command", "input", move |_| {
            update_send_button(&input_state);
            if pending.replace(true) {
                return;
            }
            let (state, composer, pending) = (input_state.clone(), grow.clone(), pending.clone());
            let callback = Closure::once_into_js(move || {
                pending.set(false);
                fit_composer(&composer);
                chat::viewport_changed(&state);
            });
            let _ = web_sys::window()
                .unwrap()
                .request_animation_frame(callback.unchecked_ref());
        });
        let coarse = web_sys::window()
            .unwrap()
            .match_media("(pointer: coarse)")
            .ok()
            .flatten()
            .is_some_and(|query| query.matches());
        bind("command", "keydown", move |event| {
            let Some(key) = event.dyn_ref::<web_sys::KeyboardEvent>() else {
                return;
            };
            if key.key() == "Enter" && !key.shift_key() && !key.is_composing() && !coarse {
                event.prevent_default();
                if let Some(form) = composer.form() {
                    let _ = form.request_submit();
                }
            }
        });
    }
    {
        let state = state.clone();
        let pending = Rc::new(Cell::new(false));
        on_window("resize", move |_| {
            if pending.replace(true) {
                return;
            }
            let (state, pending) = (state.clone(), pending.clone());
            let callback = Closure::once_into_js(move || {
                pending.set(false);
                if live::hosted_selected(&state) && !live::idle(&state) {
                    live::refit_if_narrowed(&state);
                }
            });
            let _ = web_sys::window()
                .unwrap()
                .set_timeout_with_callback_and_timeout_and_arguments_0(
                    callback.unchecked_ref(),
                    250,
                );
        });
    }
    {
        let state = state.clone();
        bind("reload-sessions", "click", move |_| {
            refresh_sessions(state.clone())
        });
    }
    {
        let state = state.clone();
        bind("refresh-output", "click", move |_| {
            refresh(state.clone(), false)
        });
    }
    {
        let state = state.clone();
        bind("session-list", "click", move |event| {
            if state.borrow().busy {
                return;
            }
            let Some(target) = event.target().and_then(|e| e.dyn_into::<Element>().ok()) else {
                return;
            };
            let Some(button) = target.closest("[data-session]").ok().flatten() else {
                return;
            };
            let Some(id) = button.get_attribute("data-session") else {
                return;
            };
            let selected = state
                .borrow()
                .sessions
                .iter()
                .find(|session| session.id == id)
                .cloned();
            if let Some(selected) = selected {
                select_session(&state, selected);
            }
        });
    }
    {
        let state = state.clone();
        bind("back", "click", move |_| {
            if state.borrow().busy {
                return;
            }
            {
                let mut s = state.borrow_mut();
                s.selected = None;
                s.snapshot_ready = false;
                s.etag = None;
            }
            live::stop(&state);
            remember(SESSION_KEY, None);
            input("auto-refresh").set_checked(false);
            textarea().set_value("");
            text("output", "选择窗口后读取输出。");
            render_selection(&state);
            render_sessions(&state);
            update_controls(&state);
        });
    }
    {
        let state = state.clone();
        bind("send-form", "submit", move |event| {
            event.prevent_default();
            submit_message(&state, textarea().value());
        });
    }
    {
        let state = state.clone();
        bind("terminal-content", "click", move |event| {
            let Some(target) = event.target().and_then(|e| e.dyn_into::<Element>().ok()) else {
                return;
            };
            if let Some(summary) = target.closest("summary").ok().flatten() {
                chat::inspect_tool(&state, &summary);
                return;
            }
            if let Some(example) = target
                .closest("[data-example]")
                .ok()
                .flatten()
                .and_then(|button| button.get_attribute("data-example"))
            {
                submit_message(&state, example);
                return;
            }
            if let Some(id) = target
                .closest("[data-retry]")
                .ok()
                .flatten()
                .and_then(|button| button.get_attribute("data-retry"))
            {
                if let Some(value) = chat::retry_text(&state, &id) {
                    submit_message(&state, value);
                }
                return;
            }
            if target.closest("[data-copy-code]").ok().flatten().is_some() {
                copy_code(&state, &target);
                return;
            }
            let Some(button) = target.closest("[data-key]").ok().flatten() else {
                return;
            };
            let Some(key) = button.get_attribute("data-key") else {
                return;
            };
            if let Ok(key) = serde_json::from_value::<Key>(serde_json::Value::String(key)) {
                send_action(state.clone(), Action::Key { key });
            }
        });
    }
    bind("keys-toggle", "click", move |_| {
        shortcuts(element("app").get_attribute("data-shortcuts").as_deref() != Some("open"));
    });
    {
        let state = state.clone();
        bind("chat-scroll", "scroll", move |_| chat::on_scroll(&state));
    }
    for event in ["wheel", "pointerdown", "keydown"] {
        let state = state.clone();
        let callback = Closure::<dyn FnMut(Event)>::new(move |_| chat::user_scroll_intent(&state));
        let options = web_sys::AddEventListenerOptions::new();
        options.set_passive(true);
        element("chat-scroll")
            .add_event_listener_with_callback_and_add_event_listener_options(
                event,
                callback.as_ref().unchecked_ref(),
                &options,
            )
            .unwrap();
        callback.forget();
    }
    {
        let state = state.clone();
        bind("chat-scroll", "scrollend", move |_| {
            chat::scroll_finished(&state)
        });
    }
    {
        let state = state.clone();
        bind("chat-new-messages", "click", move |_| {
            chat::jump_to_latest(&state)
        });
    }
    {
        let state = state.clone();
        bind("auto-refresh", "change", move |_| {
            if input("auto-refresh").checked() {
                refresh(state.clone(), false);
            }
        });
    }
    {
        let state = state.clone();
        let callback = Closure::<dyn FnMut(Event)>::new(move |_| {
            if document().hidden() {
                live::pause(&state);
                return;
            }
            if live::hosted_selected(&state) && live::idle(&state) {
                live::start(&state);
            } else if auto_refresh_due(&state) {
                refresh(state.clone(), true);
            }
        });
        document()
            .add_event_listener_with_callback("visibilitychange", callback.as_ref().unchecked_ref())
            .unwrap();
        callback.forget();
    }
    {
        let state = state.clone();
        let interval = Closure::<dyn FnMut()>::new(move || {
            chat::tick(&state);
            if auto_refresh_due(&state) {
                refresh(state.clone(), true);
            }
        });
        web_sys::window()
            .unwrap()
            .set_interval_with_callback_and_timeout_and_arguments_0(
                interval.as_ref().unchecked_ref(),
                250,
            )
            .unwrap();
        interval.forget();
    }
    match (scanned, recall(TOKEN_KEY)) {
        (Some(token), _) => connect(&state, token, false),
        (None, Some(token)) => {
            show_scan_status("正在恢复上次的连接…", false);
            connect(&state, token, true);
        }
        (None, None) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::parse_pairing_fragment;

    #[test]
    fn accepts_only_a_single_full_hex_pairing_token() {
        let lower = "a1".repeat(32);
        let upper = "AF".repeat(32);
        for token in [&lower, &upper] {
            let fragment = format!("#pair={token}");
            assert_eq!(parse_pairing_fragment(&fragment), Ok(Some(token.as_str())));
        }
        assert_eq!(parse_pairing_fragment(""), Ok(None));
    }

    #[test]
    fn rejects_malformed_or_ambiguous_pairing_links() {
        let token = "ab".repeat(32);
        for fragment in [
            "#".into(),
            "#pair=".into(),
            format!("pair={token}"),
            format!("#Pair={token}"),
            format!("#pair={}", "a".repeat(63)),
            format!("#pair={}", "a".repeat(65)),
            format!("#pair={}g", "a".repeat(63)),
            format!("#pair={} ", "a".repeat(63)),
            format!("#pair={}\n", "a".repeat(63)),
            format!("#pair={}é", "a".repeat(62)),
            format!("#pair={token}&next=/api/sessions"),
            format!("#pair={token}#other"),
            format!("#pair={token}&pair={token}"),
            format!("#pair=%61{}", "a".repeat(63)),
        ] {
            assert!(parse_pairing_fragment(&fragment).is_err());
        }
    }
}
