use pocket_protocol::{ActionRequest, ActionResult, Sessions, Snapshot};
use std::{
    sync::mpsc::{self, RecvTimeoutError, SyncSender},
    time::Duration,
};
use tokio::sync::oneshot;

type Reply<T> = oneshot::Sender<Result<T, String>>;

enum Request {
    Sessions(Reply<Sessions>),
    Snapshot(String, Reply<Snapshot>),
    Action(String, ActionRequest, Reply<ActionResult>),
}

/// One thread: a request cancelled before it starts can never inject input later.
#[derive(Clone)]
pub struct Desktop {
    sender: SyncSender<Request>,
}

impl Desktop {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::sync_channel(4);
        std::thread::spawn(move || {
            let mut desktop = platform::Desktop::default();
            loop {
                let request = match receiver.recv_timeout(Duration::from_millis(500)) {
                    Ok(request) => request,
                    Err(RecvTimeoutError::Timeout) => {
                        platform::with_pool(|| desktop.idle());
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                platform::with_pool(|| match request {
                    Request::Sessions(reply) if !reply.is_closed() => {
                        let _ = reply.send(desktop.sessions());
                    }
                    Request::Snapshot(id, reply) if !reply.is_closed() => {
                        let _ = reply.send(desktop.snapshot(&id));
                    }
                    Request::Action(id, request, reply) if !reply.is_closed() => {
                        let _ = reply.send(desktop.action(&id, request));
                    }
                    _ => {}
                });
            }
        });
        Self { sender }
    }

    fn send(&self, request: Request) -> Result<(), String> {
        self.sender
            .try_send(request)
            .map_err(|_| "电脑端正忙或已停止。请稍后刷新；输入不会自动重发。".to_owned())
    }

    pub async fn sessions(&self) -> Result<Sessions, String> {
        let (reply, receive) = oneshot::channel();
        self.send(Request::Sessions(reply))?;
        receive.await.map_err(|_| "电脑连接已停止".to_owned())?
    }

    pub async fn snapshot(&self, id: String) -> Result<Snapshot, String> {
        let (reply, receive) = oneshot::channel();
        self.send(Request::Snapshot(id, reply))?;
        receive.await.map_err(|_| "电脑连接已停止".to_owned())?
    }

    pub async fn action(&self, id: String, action: ActionRequest) -> Result<ActionResult, String> {
        let (reply, receive) = oneshot::channel();
        self.send(Request::Action(id, action, reply))?;
        receive
            .await
            .map_err(|_| "连接中断，输入结果未知。请查看电脑，勿重复发送。".to_owned())?
    }
}

#[cfg(target_os = "macos")]
#[path = "native_macos.rs"]
mod platform;

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;
    #[derive(Default)]
    pub struct Desktop;
    pub fn with_pool(f: impl FnOnce()) {
        f();
    }
    impl Desktop {
        pub fn sessions(&mut self) -> Result<Sessions, String> {
            Err("当前版本仅支持 macOS".into())
        }
        pub fn snapshot(&mut self, _: &str) -> Result<Snapshot, String> {
            Err("当前版本仅支持 macOS".into())
        }
        pub fn action(&mut self, _: &str, _: ActionRequest) -> Result<ActionResult, String> {
            Err("当前版本仅支持 macOS".into())
        }
        pub fn idle(&mut self) {}
    }
}
