//! Finding and running ffmpeg / ffprobe.

use crate::config::ToolsMode;
use crate::tools;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

fn works(path: &Path) -> bool {
    command(path)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The first ffmpeg of `candidates` that runs together with an ffprobe next to it.
fn first_working(candidates: Vec<PathBuf>) -> Option<Tools> {
    for ffmpeg in candidates {
        if !works(&ffmpeg) {
            continue;
        }
        let ffprobe = match ffmpeg.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(dir) => dir.join(exe_name("ffprobe")),
            None => PathBuf::from(exe_name("ffprobe")),
        };
        if works(&ffprobe) {
            return Some(Tools { ffmpeg, ffprobe });
        }
    }
    None
}

/// Looks for ffmpeg (and ffprobe next to it) as the mode says:
/// - `Auto`: the tools folder (where Tools setup saves them), the folder of the program, PATH,
///   then the usual Homebrew folders (macOS apps don't get the shell's PATH).
/// - `Manual`: ffmpeg only at `ffmpeg_path` (a folder or ffmpeg's file; empty: nothing is found).
/// - `Downloaded`: ffmpeg and ffprobe only in the tools folder.
pub fn locate(mode: ToolsMode, ffmpeg_path: &str) -> Option<Tools> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    match mode {
        ToolsMode::Manual => {
            let configured = ffmpeg_path.trim();
            if configured.is_empty() {
                return None;
            }
            let p = PathBuf::from(configured);
            candidates.push(if p.is_dir() { p.join(exe_name("ffmpeg")) } else { p });
        }
        ToolsMode::Downloaded => {
            candidates.extend(tools::tools_dir().map(|d| d.join(exe_name("ffmpeg"))));
        }
        ToolsMode::Auto => {
            // The tools folder, then the folder of the program.
            for dir in tools::search_dirs("") {
                candidates.push(dir.join(exe_name("ffmpeg")));
            }
            candidates.push(PathBuf::from(exe_name("ffmpeg")));
            for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
                candidates.push(Path::new(dir).join("ffmpeg"));
            }
        }
    }
    first_working(candidates)
}

/// A command that never opens a console window on Windows.
pub fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Keeps Ctrl+C in the terminal from ending an export's child while the window asks what to do: unix sends it to
/// the whole process group, so the child gets one of its own.
pub fn own_group(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_without_a_path_finds_nothing() {
        assert!(locate(ToolsMode::Manual, "  ").is_none());
        assert!(locate(ToolsMode::Manual, "/no/such/folder/ffmpeg").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn an_export_child_has_a_process_group_of_its_own() {
        let mut child = own_group(Command::new("sleep").arg("10")).spawn().unwrap();
        // SAFETY: getpgid only reads; 0 is this process.
        let (ours, theirs) = unsafe { (libc::getpgid(0), libc::getpgid(child.id() as libc::pid_t)) };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(theirs, child.id() as libc::pid_t);
        assert_ne!(theirs, ours);
    }
}
