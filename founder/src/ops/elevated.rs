//! Native macOS administrator authentication for local file operations that fail with
//! `PermissionDenied` (e.g. root-owned `.app` bundles in `/Applications`, Mac App Store apps,
//! or system-protected user directories outside SIP).
//!
//! Uses macOS's own `SecurityAgent` prompt (`osascript` `do shell script ... with administrator
//! privileges`, supporting Touch ID, Apple Watch, and admin password) with strict POSIX
//! single-quote escaping and `--` option terminators. Never bypasses SIP or TCC silently.

use std::io;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use block2::RcBlock;
use finder_fs::ops::{Done, Op, Restore, check_name};
use gpui::Context;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertThirdButtonReturn, NSModalResponse,
};
use objc2_foundation::NSString;

use crate::app::FinderDemo;
use crate::ops::After;
use crate::ops::jobs::JobRow;

pub(crate) const APP_MANAGEMENT_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AppManagement";

#[derive(Debug)]
pub(crate) enum ElevatedError {
    Cancelled,
    Failed(String),
}

/// Returns `true` if `path` is protected by macOS System Integrity Protection (SIP),
/// where even root cannot modify or delete it.
pub(crate) fn is_sip_protected(path: &Path) -> bool {
    let s = path.to_string_lossy();
    // `/System/Volumes/Data/...` is the writable user data volume, not SIP-sealed system files.
    if s.starts_with("/System/Volumes/Data") {
        return false;
    }
    s == "/System"
        || s.starts_with("/System/")
        || s == "/usr"
        || s == "/usr/bin"
        || s.starts_with("/usr/bin/")
        || s == "/usr/lib"
        || s.starts_with("/usr/lib/")
        || s == "/usr/sbin"
        || s.starts_with("/usr/sbin/")
        || s == "/bin"
        || s.starts_with("/bin/")
        || s == "/sbin"
        || s.starts_with("/sbin/")
}

/// Returns `true` if `path` is an application bundle (`.app`) or inside one under
/// `/Applications` or `~/Applications`.
pub(crate) fn is_app_bundle(path: &Path) -> bool {
    let has_app = path.components().any(|comp| {
        comp.as_os_str()
            .to_str()
            .is_some_and(|name| name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".app"))
    });
    if !has_app {
        return false;
    }
    let home_apps = crate::home().join("Applications");
    path.starts_with("/Applications") || path.starts_with(&home_apps)
}

/// Strict POSIX shell single-quote escaping: `'foo'\''bar'`.
pub(crate) fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Escapes a string for embedding inside an AppleScript double-quoted literal.
pub(crate) fn applescript_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn op_items(op: &Op) -> Vec<PathBuf> {
    match op {
        Op::Trash(items) | Op::DeleteImmediately(items) => items.clone(),
        Op::Move { items, .. } => items.clone(),
        Op::Rename { path, .. } => vec![path.clone()],
        _ => Vec::new(),
    }
}

pub(crate) fn can_elevate(op: &Op) -> bool {
    let items = op_items(op);
    if items.is_empty() {
        return false;
    }
    let all_local = items
        .iter()
        .all(|p| !crate::remote::is_remote(&p.to_string_lossy()));
    let dest_local = match op {
        Op::Move { into, .. } => !crate::remote::is_remote(&into.to_string_lossy()),
        _ => true,
    };
    all_local && dest_local
}

fn action_phrase(op: &Op) -> &'static str {
    match op {
        Op::Trash(_) => "move to the Trash",
        Op::DeleteImmediately(_) => "permanently delete",
        Op::Move { .. } => "move",
        Op::Rename { .. } => "rename",
        _ => "modify",
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| finder_fs::name::display(&n.to_string_lossy()).into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Computes a non-colliding destination path inside `dir` (Finder-style `Name`, `Name 2`, ...).
fn free_slot(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !finder_fs::ops::taken(&first) {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    for n in 2..10_000u32 {
        let candidate = match ext {
            Some(ext) => dir.join(format!("{stem} {n}.{ext}")),
            None => dir.join(format!("{stem} {n}")),
        };
        if !finder_fs::ops::taken(&candidate) {
            return candidate;
        }
    }
    dir.join(format!("{name}.{}", std::process::id()))
}

fn current_uid() -> u32 {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// Finds the user's Trash folder for `item` (`~/.Trash` on the boot volume, or
/// `<volume>/.Trashes/<uid>` on an external volume).
fn trash_dir_for(item: &Path) -> Option<PathBuf> {
    let home_trash = crate::home().join(".Trash");
    // If on another mounted volume under `/Volumes/<vol>`, prefer `<vol>/.Trashes/<uid>` if it exists.
    if item.starts_with("/Volumes/") {
        let mut comps = item.components();
        let _ = comps.next(); // `/`
        let _ = comps.next(); // `Volumes`
        if let Some(vol) = comps.next() {
            let vol_root = Path::new("/Volumes").join(vol);
            let vol_trash = vol_root.join(".Trashes").join(current_uid().to_string());
            if vol_trash.is_dir() {
                return Some(vol_trash);
            }
        }
    }
    Some(home_trash)
}

fn build_script(op: &Op) -> Result<(String, Done), ElevatedError> {
    let mut lines = vec!["set -e".to_owned()];
    match op {
        Op::Trash(items) => {
            let mut results = Vec::with_capacity(items.len());
            let mut restores = Vec::with_capacity(items.len());
            for item in items {
                let trash = trash_dir_for(item).ok_or_else(|| {
                    ElevatedError::Failed("Couldn\u{2019}t locate the Trash folder.".into())
                })?;
                let name = item
                    .file_name()
                    .ok_or_else(|| ElevatedError::Failed("Invalid item path.".into()))?
                    .to_string_lossy();
                let dest = free_slot(&trash, &name);
                let src_q = shell_quote(&item.to_string_lossy());
                let trash_q = shell_quote(&trash.to_string_lossy());
                let dest_q = shell_quote(&dest.to_string_lossy());
                lines.push(format!("mkdir -p -- {trash_q}"));
                lines.push(format!("chflags -R nouchg -- {src_q} 2>/dev/null || true"));
                lines.push(format!("mv -f -- {src_q} {dest_q}"));
                restores.push(Restore {
                    item: dest.clone(),
                    to: item.clone(),
                });
                results.push(dest);
            }
            Ok((
                lines.join("\n"),
                Done {
                    results,
                    undo: (!restores.is_empty()).then_some(Op::PutBack(restores)),
                },
            ))
        }
        Op::DeleteImmediately(items) => {
            for item in items {
                let src_q = shell_quote(&item.to_string_lossy());
                lines.push(format!("chflags -R nouchg -- {src_q} 2>/dev/null || true"));
                lines.push(format!("chmod -R u+w -- {src_q} 2>/dev/null || true"));
                lines.push(format!("rm -rf -- {src_q}"));
            }
            Ok((
                lines.join("\n"),
                Done {
                    results: items.clone(),
                    undo: None,
                },
            ))
        }
        Op::Move { items, into } => {
            let mut results = Vec::with_capacity(items.len());
            let mut restores = Vec::with_capacity(items.len());
            for item in items {
                let name = item
                    .file_name()
                    .ok_or_else(|| ElevatedError::Failed("Invalid item path.".into()))?
                    .to_string_lossy();
                let dest = free_slot(into, &name);
                let src_q = shell_quote(&item.to_string_lossy());
                let dest_q = shell_quote(&dest.to_string_lossy());
                lines.push(format!("mv -n -- {src_q} {dest_q}"));
                restores.push(Restore {
                    item: dest.clone(),
                    to: item.clone(),
                });
                results.push(dest);
            }
            Ok((
                lines.join("\n"),
                Done {
                    results,
                    undo: (!restores.is_empty()).then_some(Op::PutBack(restores)),
                },
            ))
        }
        Op::Rename { path, name } => {
            check_name(name).map_err(|e| ElevatedError::Failed(e.to_string()))?;
            let dir = path
                .parent()
                .ok_or_else(|| ElevatedError::Failed("Item has no parent folder.".into()))?;
            let dest = dir.join(name);
            let old_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let src_q = shell_quote(&path.to_string_lossy());
            let dest_q = shell_quote(&dest.to_string_lossy());
            lines.push(format!("mv -n -- {src_q} {dest_q}"));
            Ok((
                lines.join("\n"),
                Done {
                    results: vec![dest.clone()],
                    undo: Some(Op::Rename {
                        path: dest,
                        name: old_name,
                    }),
                },
            ))
        }
        _ => Err(ElevatedError::Failed(
            "This operation can\u{2019}t be elevated.".into(),
        )),
    }
}

/// Runs `op` with macOS administrator privileges via `osascript` (native Touch ID / password sheet).
/// Must be called from a background thread.
pub(crate) fn run_elevated(op: &Op) -> Result<Done, ElevatedError> {
    let (shell_script, done) = build_script(op)?;
    let applescript = format!(
        "do shell script {} with administrator privileges",
        applescript_quote(&shell_script)
    );
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ElevatedError::Failed(format!("Couldn\u{2019}t start authentication: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(applescript.as_bytes())
            .map_err(|e| ElevatedError::Failed(format!("Couldn\u{2019}t send script: {e}")))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| ElevatedError::Failed(format!("Authentication failed: {e}")))?;
    if output.status.success() {
        return Ok(done);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if stderr.contains("(-128)") || stderr.contains("User canceled") {
        return Err(ElevatedError::Cancelled);
    }
    let clean = stderr
        .split("execution error: ")
        .nth(1)
        .unwrap_or(&stderr)
        .trim();
    Err(ElevatedError::Failed(if clean.is_empty() {
        "The operation couldn\u{2019}t be completed.".into()
    } else {
        clean.to_owned()
    }))
}

impl FinderDemo {
    /// When a local file operation fails with `PermissionDenied`, offers native macOS
    /// administrator authentication (and App Management settings for `.app` bundles), or explains
    /// SIP protection for `/System` items. Returns `true` if handled.
    pub(crate) fn handle_permission_denied(
        &mut self,
        row: &JobRow,
        failed_op: Op,
        error: &io::Error,
        cx: &mut Context<Self>,
    ) -> bool {
        if error.kind() != io::ErrorKind::PermissionDenied || !can_elevate(&failed_op) {
            return false;
        }
        let items = op_items(&failed_op);
        if let Some(sip) = items.iter().find(|p| is_sip_protected(p)) {
            let name = display_name(sip);
            self.complain(&format!(
                "\u{201c}{name}\u{201d} can\u{2019}t be modified or deleted because it\u{2019}s required by macOS."
            ));
            return true;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(window) = self.host.clone() else {
            return false;
        };
        let verb = action_phrase(&failed_op);
        let headline = if items.len() == 1 {
            format!(
                "\u{201c}{}\u{201d} requires administrator permission to {verb}.",
                display_name(&items[0])
            )
        } else {
            format!(
                "{} items require administrator permission to {verb}.",
                items.len()
            )
        };
        let has_app = items.iter().any(|p| is_app_bundle(p));
        let detail = if has_app {
            "macOS protects apps in Applications. Click Authenticate to proceed with Touch ID or an administrator password, or allow cbx finder in System Settings > Privacy & Security > App Management for one-click access."
        } else {
            "Click Authenticate to continue with Touch ID or an administrator password."
        };

        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(&headline));
        alert.setInformativeText(&NSString::from_str(detail));
        alert.addButtonWithTitle(&NSString::from_str("Authenticate\u{2026}"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        if has_app {
            alert.addButtonWithTitle(&NSString::from_str("Open Privacy Settings"));
        }

        let sound = row.sound;
        let after = row.after;
        let record = row.record;
        let conflict = row.conflict;
        let this = cx.entity().downgrade();
        let async_cx = cx.to_async();
        let handler = RcBlock::new(move |response: NSModalResponse| {
            if response == NSAlertThirdButtonReturn && has_app {
                let cx = async_cx.clone();
                let _ = cx.update(|cx| cx.open_url(APP_MANAGEMENT_SETTINGS));
                return;
            }
            if response != NSAlertFirstButtonReturn {
                return;
            }
            let op_for_run = failed_op.clone();
            let this = this.clone();
            let mut cx = async_cx.clone();
            let _ = this.update(&mut cx, |_, cx| {
                cx.spawn(async move |this, cx| {
                    let op_bg = op_for_run.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move { run_elevated(&op_bg) })
                        .await;
                    this.update(cx, |this, cx| match result {
                        Ok(done) => {
                            this.finish_elevated(
                                op_for_run,
                                conflict,
                                after,
                                record,
                                sound,
                                done,
                                cx,
                            );
                            cx.notify();
                        }
                        Err(ElevatedError::Cancelled) => {
                            if after == After::Rename {
                                this.typed_ahead = None;
                            }
                        }
                        Err(ElevatedError::Failed(msg)) => {
                            if after == After::Rename {
                                this.typed_ahead = None;
                            }
                            this.complain(&msg);
                        }
                    })
                    .ok();
                })
                .detach();
            });
        });
        alert.beginSheetModalForWindow_completionHandler(&window, Some(&handler));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_handles_metacharacters_and_single_quotes() {
        assert_eq!(shell_quote("/Applications/Foo Bar.app"), "'/Applications/Foo Bar.app'");
        assert_eq!(shell_quote("/tmp/O'Brien's App.app"), "'/tmp/O'\\''Brien'\\''s App.app'");
        assert_eq!(shell_quote("$(rm -rf /) `id` $HOME"), "'$(rm -rf /) `id` $HOME'");
    }

    #[test]
    fn applescript_quote_escapes_backslashes_and_quotes() {
        assert_eq!(
            applescript_quote("mv -- '/tmp/a \"b\"\\c' '/tmp/d'"),
            "\"mv -- '/tmp/a \\\"b\\\"\\\\c' '/tmp/d'\""
        );
    }

    #[test]
    fn sip_detection_distinguishes_system_from_data_and_applications() {
        assert!(is_sip_protected(Path::new("/System/Applications/Safari.app")));
        assert!(is_sip_protected(Path::new("/usr/bin/env")));
        assert!(!is_sip_protected(Path::new("/Applications/Discord.app")));
        assert!(!is_sip_protected(Path::new("/System/Volumes/Data/Applications/Foo.app")));
        assert!(!is_sip_protected(Path::new("/Users/alice/Downloads/test.txt")));
    }

    #[test]
    fn app_bundle_detection_matches_applications_folder() {
        assert!(is_app_bundle(Path::new("/Applications/Xcode.app")));
        assert!(is_app_bundle(Path::new("/Applications/Foo.app/Contents/MacOS/Foo")));
        assert!(!is_app_bundle(Path::new("/Applications/Notes.txt")));
        assert!(!is_app_bundle(Path::new("/tmp/MyApp.app")));
    }
}
