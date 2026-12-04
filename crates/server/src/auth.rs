use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use subtle::ConstantTimeEq;

pub fn prepare_directory(path: &Path) -> io::Result<()> {
    if path.exists() {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(io::Error::other("状态目录必须是真实目录，不能是符号链接"));
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(path)?;
    }
    Ok(())
}

pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

pub fn read_private(path: &Path) -> io::Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(io::Error::other("凭据文件必须是真实文件，不能是符号链接"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("凭据文件权限过宽，请将其设为 600"));
        }
    }
    fs::read_to_string(path)
}

pub fn fresh_token() -> io::Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn load_or_create_token(directory: &Path) -> io::Result<String> {
    let path = directory.join("token");
    match read_private(&path) {
        Ok(token) => {
            let token = token.trim();
            if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(io::Error::other(
                    "配对码文件格式错误，请移走该文件后重启生成新配对码",
                ));
            }
            Ok(token.to_owned())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let token = fresh_token()?;
            write_private(&path, format!("{token}\n").as_bytes())?;
            Ok(token)
        }
        Err(error) => Err(error),
    }
}

pub fn matches(expected: &str, presented: &str) -> bool {
    expected.as_bytes().ct_eq(presented.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_random_persistent_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create_token(dir.path()).unwrap();
        assert_eq!(first.len(), 64);
        assert_eq!(first, load_or_create_token(dir.path()).unwrap());
        let other = tempfile::tempdir().unwrap();
        assert_ne!(first, load_or_create_token(other.path()).unwrap());
        assert!(matches(&first, &first));
        assert!(!matches(&first, "incorrect"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(dir.path().join("token"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_credentials_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let actual = dir.path().join("actual");
        write_private(&actual, b"irrelevant").unwrap();
        std::os::unix::fs::symlink(actual, dir.path().join("token")).unwrap();
        assert!(load_or_create_token(dir.path()).is_err());
    }
}
