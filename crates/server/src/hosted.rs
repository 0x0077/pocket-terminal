use crate::chat;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use pocket_protocol::{Action, ActionResult, App, Frame, Key, Session, Snapshot, Term};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::Path,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{process::Child, sync::Notify};

const DEFAULT_SIZE: (u16, u16) = (40, 120);
const MIN_SIZE: (u16, u16) = (8, 20);
const MAX_SIZE: (u16, u16) = (300, 500);
const LOG_CAPACITY: usize = 2 * 1024 * 1024;
const MAX_FRAME: usize = 256 * 1024;
const RELEASE_AFTER: Duration = Duration::from_secs(5);

struct Screen {
    term: Term,
    log: VecDeque<u8>,
    start: u64,
    epoch: u64,
    exited: bool,
}

impl Screen {
    fn end(&self) -> u64 {
        self.start + self.log.len() as u64
    }
}

pub struct Host {
    title: String,
    master: Mutex<File>,
    screen: Mutex<Screen>,
    pub changed: Notify,
    local_tty: bool,
    remote_sized: AtomicBool,
    watchers: AtomicUsize,
    left_at: Mutex<Instant>,
    chat: Option<Mutex<chat::Feed>>,
    seen: Mutex<VecDeque<u64>>,
}

pub struct Watcher(Arc<Host>);

impl Drop for Watcher {
    fn drop(&mut self) {
        *self.0.left_at.lock().unwrap() = Instant::now();
        self.0.watchers.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Host {
    pub fn spawn(
        command: &[String],
        title: String,
        session: Option<&Path>,
    ) -> io::Result<(Arc<Self>, Child)> {
        let local_tty = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1;
        let (rows, cols) = if local_tty {
            tty_size(libc::STDIN_FILENO).unwrap_or(DEFAULT_SIZE)
        } else {
            DEFAULT_SIZE
        };
        let (master, slave) = open_pty(rows, cols)?;
        let mut child = tokio::process::Command::new(&command[0]);
        child
            .args(&command[1..])
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        if let Some(session) = session {
            let _ = std::fs::remove_file(session);
            child.env(chat::SESSION_ENV, session);
        }
        unsafe {
            child.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = child
            .spawn()
            .map_err(|error| io::Error::other(format!("无法启动 {}：{error}", command[0])))?;
        let reader = File::from(master.try_clone()?);
        let host = Arc::new(Self {
            title,
            master: Mutex::new(File::from(master)),
            screen: Mutex::new(Screen {
                term: Term::new(rows, cols),
                log: VecDeque::new(),
                start: 0,
                epoch: 0,
                exited: false,
            }),
            changed: Notify::new(),
            local_tty,
            remote_sized: AtomicBool::new(false),
            watchers: AtomicUsize::new(0),
            left_at: Mutex::new(Instant::now()),
            chat: session.map(|_| Mutex::new(chat::Feed::default())),
            seen: Mutex::new(VecDeque::new()),
        });
        if let Some(session) = session {
            let tail = host.clone();
            let mut reader = chat::Tail::new(session.to_owned());
            std::thread::spawn(move || {
                while !tail.screen.lock().unwrap().exited {
                    if let Some(feed) = &tail.chat
                        && reader.poll(feed)
                    {
                        tail.changed.notify_waiters();
                    }
                    std::thread::sleep(chat::POLL_EVERY);
                }
            });
        }
        let pump = host.clone();
        std::thread::spawn(move || pump.pump(reader));
        if local_tty {
            let keyboard = host.clone();
            std::thread::spawn(move || keyboard.forward_keyboard());
        }
        Ok((host, child))
    }

    fn pump(&self, mut reader: File) {
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut stdout = io::stdout();
        while let Ok(read) = reader.read(&mut buffer) {
            if read == 0 {
                break;
            }
            let chunk = &buffer[..read];
            // Losing the desk terminal must not stop the session the phone still drives.
            let _ = stdout.write_all(chunk).and_then(|()| stdout.flush());
            let mut screen = self.screen.lock().unwrap();
            screen.term.process(chunk);
            screen.log.extend(chunk);
            let excess = screen.log.len().saturating_sub(LOG_CAPACITY);
            if excess > 0 {
                screen.log.drain(..excess);
                screen.start += excess as u64;
            }
            drop(screen);
            self.changed.notify_waiters();
        }
        self.screen.lock().unwrap().exited = true;
        self.changed.notify_waiters();
    }

    pub fn watch(self: &Arc<Self>) -> Watcher {
        self.watchers.fetch_add(1, Ordering::SeqCst);
        Watcher(self.clone())
    }

    // Exiting at once would drop open sockets before the phone sees the final frame.
    pub async fn drain(&self, limit: Duration) {
        let deadline = tokio::time::Instant::now() + limit;
        while self.watchers.load(Ordering::SeqCst) > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn forward_keyboard(&self) {
        let mut stdin = io::stdin().lock();
        let mut buffer = [0_u8; 4096];
        while let Ok(read) = stdin.read(&mut buffer) {
            if read == 0 {
                break;
            }
            if self.remote_sized.load(Ordering::SeqCst) {
                self.fit_local();
            }
            if self.write(&buffer[..read]).is_err() {
                break;
            }
        }
    }

    // The phone may only be reconnecting, so the computer takes its size back after a grace period.
    pub fn release_if_unwatched(&self) {
        if self.remote_sized.load(Ordering::SeqCst)
            && self.watchers.load(Ordering::SeqCst) == 0
            && self.left_at.lock().unwrap().elapsed() >= RELEASE_AFTER
        {
            self.fit_local();
        }
    }

    pub fn fit_local(&self) {
        self.remote_sized.store(false, Ordering::SeqCst);
        if self.local_tty
            && let Some((rows, cols)) = tty_size(libc::STDIN_FILENO)
        {
            let _ = self.resize(rows, cols);
        }
    }

    pub fn resize_remote(&self, rows: u16, cols: u16) -> Result<(), String> {
        let rows = rows.clamp(MIN_SIZE.0, MAX_SIZE.0);
        let cols = cols.clamp(MIN_SIZE.1, MAX_SIZE.1);
        self.resize(rows, cols)
            .map_err(|error| format!("无法调整终端尺寸：{error}"))?;
        self.remote_sized.store(self.local_tty, Ordering::SeqCst);
        Ok(())
    }

    fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        let master = self.master.lock().unwrap();
        let mut screen = self.screen.lock().unwrap();
        let (now_rows, now_cols) = screen.term.screen().size();
        if (now_rows.get(), now_cols.get()) == (rows, cols) {
            return Ok(());
        }
        set_size(master.as_raw_fd(), rows, cols)?;
        screen.term.set_size(rows, cols);
        screen.epoch += 1;
        drop(screen);
        self.changed.notify_waiters();
        Ok(())
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let mut master = self.master.lock().unwrap();
        master.write_all(bytes)?;
        master.flush()
    }

    // A retried send after a network switch may already have arrived once; typing it twice would be worse than a gap.
    pub fn first_time(&self, id: u64) -> bool {
        let mut seen = self.seen.lock().unwrap();
        if seen.contains(&id) {
            return false;
        }
        if seen.len() == 256 {
            seen.pop_front();
        }
        seen.push_back(id);
        true
    }

    pub fn frame(&self, from: Option<u64>, epoch: u64, chat: Option<(u64, u64)>) -> (Frame, bool) {
        let chat = self
            .chat
            .as_ref()
            .and_then(|feed| feed.lock().unwrap().delta(chat));
        let (mut frame, fresh) = self.terminal_frame(from, epoch);
        let fresh = fresh || chat.is_some();
        frame.chat = chat;
        (frame, fresh)
    }

    fn terminal_frame(&self, from: Option<u64>, epoch: u64) -> (Frame, bool) {
        let screen = self.screen.lock().unwrap();
        let (rows, cols) = screen.term.screen().size();
        let end = screen.end();
        let mut frame = Frame {
            next: end,
            epoch: screen.epoch,
            rows: rows.get(),
            cols: cols.get(),
            exited: screen.exited,
            ..Frame::default()
        };
        match from {
            Some(from) if epoch == screen.epoch && (screen.start..=end).contains(&from) => {
                let skip = (from - screen.start) as usize;
                let take = (end - from).min(MAX_FRAME as u64) as usize;
                frame.next = from + take as u64;
                if take > 0 {
                    let bytes: Vec<u8> = screen.log.range(skip..skip + take).copied().collect();
                    frame.data = Some(BASE64.encode(bytes));
                }
                let fresh = take > 0 || screen.exited;
                (frame, fresh)
            }
            _ => {
                frame.reset = Some(BASE64.encode(screen.term.screen().state_formatted()));
                frame.history = Some(screen.term.history().map(str::to_owned).collect());
                (frame, true)
            }
        }
    }

    pub fn session(&self) -> Session {
        Session {
            id: HOSTED_ID.into(),
            app: App::Hosted,
            title: self.title.clone(),
            detail: "Pocket Terminal 托管 · 实时输出，锁屏可用".into(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            session: self.session(),
            text: self.screen.lock().unwrap().term.screen().contents(),
            truncated: false,
            captured_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }

    pub async fn act(&self, action: Action) -> Result<ActionResult, String> {
        let (application_cursor, bracketed) = {
            let guard = self.screen.lock().unwrap();
            let screen = guard.term.screen();
            (screen.application_cursor(), screen.bracketed_paste())
        };
        let failed = |error: io::Error| format!("写入终端失败：{error}");
        match action {
            Action::Text { text, enter } => {
                let payload = if bracketed {
                    format!("\x1b[200~{text}\x1b[201~")
                } else {
                    text
                };
                self.write(payload.as_bytes()).map_err(failed)?;
                if enter {
                    // A CR in the same read as the text is taken as part of the paste, not a submit.
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    self.write(b"\r").map_err(failed)?;
                }
            }
            Action::Key { key } => {
                let bytes = key_bytes(key, application_cursor)
                    .ok_or("托管终端只有一个会话，没有标签或面板可切换。")?;
                self.write(bytes).map_err(failed)?;
            }
        }
        Ok(ActionResult {
            message: "已发送。".into(),
        })
    }
}

pub const HOSTED_ID: &str = "hosted";

fn key_bytes(key: Key, application_cursor: bool) -> Option<&'static [u8]> {
    let arrow = |normal: &'static [u8], application: &'static [u8]| {
        if application_cursor {
            application
        } else {
            normal
        }
    };
    Some(match key {
        Key::Enter => b"\r",
        Key::Interrupt => b"\x03",
        Key::Tab => b"\t",
        Key::BackTab => b"\x1b[Z",
        Key::Escape => b"\x1b",
        Key::Up => arrow(b"\x1b[A", b"\x1bOA"),
        Key::Down => arrow(b"\x1b[B", b"\x1bOB"),
        Key::Right => arrow(b"\x1b[C", b"\x1bOC"),
        Key::Left => arrow(b"\x1b[D", b"\x1bOD"),
        Key::NextTab | Key::PreviousTab | Key::NextPane | Key::PreviousPane => return None,
    })
}

fn winsize(rows: u16, cols: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

fn open_pty(rows: u16, cols: u16) -> io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (0, 0);
    let mut size = winsize(rows, cols);
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((master, slave))
}

fn tty_size(fd: RawFd) -> Option<(u16, u16)> {
    let mut size = winsize(0, 0);
    (unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } == 0
        && size.ws_row > 0
        && size.ws_col > 0)
        .then_some((size.ws_row, size.ws_col))
}

fn set_size(fd: RawFd, rows: u16, cols: u16) -> io::Result<()> {
    let size = winsize(rows, cols);
    if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub struct RawMode(Option<libc::termios>);

impl RawMode {
    pub fn enter() -> Self {
        let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1
            || unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } != 0
        {
            return Self(None);
        }
        let mut raw = original;
        unsafe {
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw);
        }
        Self(Some(original))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if let Some(original) = &self.0 {
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, original) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_follow_the_application_cursor_mode() {
        assert_eq!(key_bytes(Key::Up, false), Some(&b"\x1b[A"[..]));
        assert_eq!(key_bytes(Key::Up, true), Some(&b"\x1bOA"[..]));
        assert_eq!(key_bytes(Key::BackTab, false), Some(&b"\x1b[Z"[..]));
        assert!(key_bytes(Key::NextTab, false).is_none());
    }

    #[tokio::test]
    async fn hosted_process_receives_input_and_polls_output() {
        let command = [
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "read line; echo got:$line".to_owned(),
        ];
        let (host, mut child) = Host::spawn(&command, command.join(" "), None).unwrap();
        let (first, _) = host.frame(None, 0, None);
        assert!(first.reset.is_some() && first.rows > 0);
        host.act(Action::Text {
            text: "phone".into(),
            enter: true,
        })
        .await
        .unwrap();
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let (mut next, mut seen) = (first.next, Vec::new());
        loop {
            let (frame, _) = host.frame(Some(next), first.epoch, None);
            if let Some(data) = frame.data {
                seen.extend(BASE64.decode(data).unwrap());
            }
            next = frame.next;
            if frame.exited || std::time::Instant::now() > deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(String::from_utf8_lossy(&seen).contains("got:phone"));
        assert!(host.snapshot().text.contains("got:phone"));
        let (idle, fresh) = host.frame(Some(next), first.epoch, None);
        assert!(idle.data.is_none() && idle.exited && fresh);
    }

    #[tokio::test]
    async fn resize_is_clamped_and_forces_a_resync() {
        let command = ["/bin/sh".to_owned(), "-c".to_owned(), "sleep 5".to_owned()];
        let (host, mut child) = Host::spawn(&command, command.join(" "), None).unwrap();
        let (before, _) = host.frame(None, 0, None);
        host.resize_remote(2, 1000).unwrap();
        let (after, fresh) = host.frame(Some(before.next), before.epoch, None);
        assert!(fresh && after.reset.is_some());
        assert_eq!((after.rows, after.cols), (MIN_SIZE.0, MAX_SIZE.1));
        let (idle, fresh) = host.frame(Some(after.next), after.epoch, None);
        assert!(!fresh && idle.data.is_none() && idle.reset.is_none());
        host.resize_remote(2, 1000).unwrap();
        let (same, fresh) = host.frame(Some(after.next), after.epoch, None);
        assert!(!fresh && same.reset.is_none());
        let _ = child.start_kill();
    }

    #[tokio::test]
    async fn size_is_released_only_after_the_last_watcher_has_been_gone_a_while() {
        let command = ["/bin/sh".to_owned(), "-c".to_owned(), "sleep 5".to_owned()];
        let (host, mut child) = Host::spawn(&command, command.join(" "), None).unwrap();
        host.remote_sized.store(true, Ordering::SeqCst);
        let watcher = host.watch();
        host.release_if_unwatched();
        assert!(host.remote_sized.load(Ordering::SeqCst));
        drop(watcher);
        host.release_if_unwatched();
        assert!(host.remote_sized.load(Ordering::SeqCst));
        *host.left_at.lock().unwrap() = Instant::now() - RELEASE_AFTER;
        host.release_if_unwatched();
        assert!(!host.remote_sized.load(Ordering::SeqCst));
        let _ = child.start_kill();
    }
}
