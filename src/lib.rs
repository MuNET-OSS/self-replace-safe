//! 安全地替换正在运行的可执行文件，并清理自更新留下的临时文件。
//!
//! 背景：`self-replace` 在 Windows 上把「等进程退出后删旧文件」挂在 `.CRT$XCV` 初始化表的钩子上。
//! 用它的项目遇到过程序目录和临时目录残留 `.<程序名>.<随机串>.__relocated__.exe`、
//! `.__selfdelete__.exe` 这类临时文件的问题。清理依赖 CRT 初始化钩子，不好排查也不好保证，
//! 所以这个 crate 不依赖它：替换用确定性的文件名，残留交给下一次启动显式清理。
//!
//! 这个 crate 不依赖任何链接器特性：
//!
//! * Windows：把运行中的 exe 改名，再把新文件放到原路径；被改名下来的旧文件由下一次启动时
//!   调用 [`clean_leftovers`] 删除。
//! * Unix：在同一个目录写一份新文件再原子改名覆盖，运行中的进程继续跑旧的 inode，不需要清理。
//!
//! macOS 的 `.app` 要整体替换并重新签名，不在这个 crate 范围内，调用方自己处理。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 替换失败时，上一次留下的临时文件可能还删不掉（旧进程没退干净），重试这么多次。
const CLEANUP_ATTEMPTS: usize = 40;
const CLEANUP_INTERVAL: Duration = Duration::from_millis(250);

/// `self-replace` 早期版本留下的随机名副本后缀。
const LEGACY_SUFFIXES: [&str; 3] = [
    ".__relocated__.exe",
    ".__selfdelete__.exe",
    ".__temp__.exe",
];

/// 用 `new_executable` 替换当前进程正在运行的可执行文件。
///
/// 成功返回时新版本已经在原路径上，调用方应该拉起新进程并尽快退出。
pub fn replace(new_executable: impl AsRef<Path>) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    replace_exe(&exe, new_executable.as_ref())
}

/// 用 `new_executable` 替换 `exe`。
///
/// 只有在 `exe` 确实是当前进程的可执行文件时才应该用这个，否则改名会失败。
pub fn replace_exe(exe: &Path, new_executable: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        replace_windows(exe, new_executable)
    }
    #[cfg(unix)]
    {
        replace_unix(exe, new_executable)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (exe, new_executable);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "当前平台不支持自替换",
        ))
    }
}

/// 清理上一次替换留下的临时文件，在程序启动时调用。
///
/// Windows 上旧进程可能还没退干净，删除会放在后台线程里重试，不阻塞启动。
pub fn clean_leftovers() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    // 替换发生在真实文件旁边，符号链接要先解析掉。
    let exe = fs::canonicalize(&exe).unwrap_or(exe);
    let (Ok(retired), Ok(staged)) = (sibling(&exe, "old"), sibling(&exe, "new")) else {
        return;
    };
    let Some(directory) = exe.parent().map(Path::to_path_buf) else {
        return;
    };
    let Some(stem) = exe
        .file_stem()
        .and_then(|value| value.to_str())
        .map(str::to_string)
    else {
        return;
    };

    std::thread::spawn(move || {
        let mut known = vec![retired, staged];
        for _ in 0..CLEANUP_ATTEMPTS {
            if !remove_leftovers(&directory, &stem, &mut known) {
                return;
            }
            std::thread::sleep(CLEANUP_INTERVAL);
        }
    });
}

/// 返回是否还有删不掉的文件。
fn remove_leftovers(directory: &Path, stem: &str, known: &mut Vec<PathBuf>) -> bool {
    let prefix = format!(".{stem}.");
    for base in [directory.to_path_buf(), std::env::temp_dir()] {
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if is_legacy_copy(name, &prefix) {
                known.push(entry.path());
            }
        }
    }

    let mut pending = false;
    for target in known.iter() {
        match fs::remove_file(target) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => pending = true,
        }
    }
    pending
}

/// `self-replace` 留下的随机名副本长这样：`.<程序名>.<32 个随机字母>.__relocated__.exe`。
fn is_legacy_copy(name: &str, prefix: &str) -> bool {
    name.starts_with(prefix) && LEGACY_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

/// 程序旁边的临时文件路径，例如 `.<程序名>.old.exe`。
fn sibling(exe: &Path, tag: &str) -> io::Result<PathBuf> {
    let stem = exe.file_stem().and_then(|value| value.to_str()).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "可执行文件名不是合法的 UTF-8")
    })?;
    let extension = if cfg!(windows) { ".exe" } else { "" };
    Ok(exe.with_file_name(format!(".{stem}.{tag}{extension}")))
}

#[cfg(windows)]
fn replace_windows(exe: &Path, new_executable: &Path) -> io::Result<()> {
    let retired = sibling(exe, "old")?;
    let staged = sibling(exe, "new")?;

    // 先把新版本复制进程序目录，确认放得下再动正在运行的这个。
    let _ = fs::remove_file(&retired);
    let _ = fs::remove_file(&staged);
    fs::copy(new_executable, &staged)?;
    // Windows 允许给正在运行的可执行文件改名，腾出原路径就能放下新版本。
    fs::rename(exe, &retired)?;
    if let Err(error) = fs::rename(&staged, exe) {
        // 新文件没放上去就成砖了，尽力恢复原状。
        let _ = fs::rename(&retired, exe);
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    Ok(())
}

#[cfg(unix)]
fn replace_unix(exe: &Path, new_executable: &Path) -> io::Result<()> {
    let target = match fs::symlink_metadata(exe) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let link = fs::read_link(exe)?;
            if link.is_relative() {
                exe.parent().map(|parent| parent.join(&link)).unwrap_or(link)
            } else {
                link
            }
        }
        _ => exe.to_path_buf(),
    };

    let permissions = fs::metadata(&target)?.permissions();
    let staged = sibling(&target, "new")?;
    let result = (|| {
        fs::copy(new_executable, &staged)?;
        fs::set_permissions(&staged, permissions)?;
        fs::rename(&staged, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_is_hidden_and_next_to_the_executable() {
        let path = sibling(Path::new("/opt/app/Noron.exe"), "old").unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        #[cfg(windows)]
        assert_eq!(name, ".Noron.old.exe");
        #[cfg(unix)]
        assert_eq!(name, ".Noron.old");
        assert_eq!(path.parent().unwrap(), Path::new("/opt/app"));
    }

    #[test]
    fn legacy_copies_are_recognised() {
        let prefix = ".Noron.";
        assert!(is_legacy_copy(
            ".Noron.abcdefghijklmnopqrstuvwxyzabcdef.__relocated__.exe",
            prefix
        ));
        assert!(is_legacy_copy(
            ".Noron.abcdefghijklmnopqrstuvwxyzabcdef.__selfdelete__.exe",
            prefix
        ));
        // 别的程序的副本不能碰。
        assert!(!is_legacy_copy(".Other.abcdef.__relocated__.exe", prefix));
        // 名字对但后缀不是 self-replace 的，也不能碰。
        assert!(!is_legacy_copy(".Noron.backup.exe", prefix));
    }
}
