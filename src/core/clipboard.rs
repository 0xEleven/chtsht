use crate::error::{ChtshtError, Result};
use base64::Engine;
use std::io::Write;
use std::process::{Command, Stdio};

/// Backend that successfully handled the clipboard copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyBackend {
    Arboard,
    SystemTool(&'static str),
    Osc52,
}

impl CopyBackend {
    pub fn label(self) -> &'static str {
        match self {
            CopyBackend::Arboard => "arboard",
            CopyBackend::SystemTool(name) => name,
            CopyBackend::Osc52 => "OSC52",
        }
    }
}

/// Copy text using cascading backends:
/// 1. `arboard` native clipboard
/// 2. System clipboard tools (`wl-copy`, `xclip`, `xsel`, `pbcopy`)
/// 3. Terminal OSC 52 escape sequence (works inside SSH/tmux)
pub fn copy_to_clipboard(text: &str) -> Result<CopyBackend> {
    // 1. Native arboard
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if cb.set_text(text.to_string()).is_ok() {
            return Ok(CopyBackend::Arboard);
        }
    }

    // 2. System clipboard binaries
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard", "-i"]),
        ("xsel", &["--clipboard", "--input"]),
        ("pbcopy", &[]),
    ];

    for (bin, args) in candidates {
        if *bin == "wl-copy" && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            continue;
        }
        if try_pipe_to_command(bin, args, text) {
            return Ok(CopyBackend::SystemTool(bin));
        }
    }

    // 3. OSC 52 terminal fallback
    write_osc52(text)?;
    Ok(CopyBackend::Osc52)
}

/// Read plain text from the system clipboard (`arboard` -> `wl-paste` -> `xclip` -> `xsel` -> `pbpaste`).
pub fn read_from_clipboard() -> Result<String> {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if let Ok(txt) = cb.get_text() {
            if !txt.is_empty() {
                return Ok(txt);
            }
        }
    }

    let candidates: &[(&str, &[&str])] = &[
        ("wl-paste", &["-n"]),
        ("xclip", &["-selection", "clipboard", "-o"]),
        ("xsel", &["--clipboard", "--output"]),
        ("pbpaste", &[]),
    ];

    for (bin, args) in candidates {
        if *bin == "wl-paste" && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            continue;
        }
        if let Ok(out) = Command::new(bin)
            .args(*args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).into_owned();
                if !text.is_empty() {
                    return Ok(text);
                }
            }
        }
    }

    Err(ChtshtError::Clipboard(
        "Clipboard is empty or unavailable".to_string(),
    ))
}

fn try_pipe_to_command(bin: &str, args: &[&str], text: &str) -> bool {
    let Ok(mut child) = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };

    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(text.as_bytes()).is_err() {
            return false;
        }
    }

    child.wait().map(|s| s.success()).unwrap_or(false)
}

fn write_osc52(text: &str) -> Result<()> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let seq = if std::env::var_os("TMUX").is_some() {
        format!("\x1bPtmux;\x1b\x1b]52;c;{encoded}\x07\x1b\\")
    } else {
        format!("\x1b]52;c;{encoded}\x07")
    };

    let mut stdout = std::io::stdout();
    stdout
        .write_all(seq.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|e| ChtshtError::Clipboard(format!("OSC52 write failed: {e}")))
}
