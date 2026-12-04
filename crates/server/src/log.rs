use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::{Mutex, OnceLock},
};

static SINK: OnceLock<Mutex<File>> = OnceLock::new();

// Once a hosted program owns the terminal, stray stderr lines would corrupt its screen.
pub fn redirect(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let _ = SINK.set(Mutex::new(options.open(path)?));
    Ok(())
}

pub fn line(message: std::fmt::Arguments) {
    match SINK.get() {
        Some(file) => {
            let _ = writeln!(file.lock().unwrap(), "{message}");
        }
        None => eprintln!("{message}"),
    }
}

#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => { $crate::log::line(format_args!($($arg)*)) };
}
