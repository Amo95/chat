//! The `/chat` handoff: the link format, import decisions (pure functions, no file system
//! access) and the queue that holds links until the workspace takes them.

use futures::channel::mpsc::UnboundedSender;
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const SCHEME: &str = "uk.co.degreat.chat";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRequest {
    pub session: String,
    pub cwd: PathBuf,
}

/// What to do when a session is imported again. It never makes a second thread:
/// either reload the existing one, or just select it.
#[derive(Debug, PartialEq, Eq)]
pub enum Reimport {
    Select,
    Replace,
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn handoff_url(session: &str, cwd: &Path) -> String {
    format!("{SCHEME}://handoff?session={}&cwd={}", encode(session), encode(&cwd.to_string_lossy()))
}

pub fn parse_handoff_url(url: &str) -> Result<HandoffRequest, String> {
    let rest = url
        .strip_prefix(SCHEME)
        .and_then(|r| r.strip_prefix("://"))
        .ok_or("not a Chat link")?;
    let query = rest.strip_prefix("handoff?").ok_or("unknown action")?;
    let (mut session, mut cwd) = (None, None);
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "session" => session = decode(value),
            "cwd" => cwd = decode(value),
            _ => {}
        }
    }
    let session = session.ok_or("missing session")?;
    if !is_uuid(&session) {
        return Err("session is not a UUID".into());
    }
    let cwd = PathBuf::from(cwd.ok_or("missing cwd")?);
    if !cwd.is_absolute() {
        return Err("cwd is not an absolute path".into());
    }
    Ok(HandoffRequest { session, cwd })
}

/// 8-4-4-4-12 hex digits, either case.
pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Inputs are already canonical. Exact folder, else closest ancestor folder, else the same
/// two checks for the main repo of a worktree.
pub fn match_project(folders: &[(usize, Vec<PathBuf>)], cwd: &Path, main_repo: Option<&Path>) -> Option<usize> {
    let closest = |target: &Path| {
        folders
            .iter()
            .flat_map(|(idx, paths)| paths.iter().map(move |p| (*idx, p)))
            .filter(|(_, p)| target.starts_with(p))
            .max_by_key(|(_, p)| p.components().count())
            .map(|(idx, _)| idx)
    };
    closest(cwd).or_else(|| main_repo.and_then(closest))
}

/// Reload the thread only when the session is newer and the thread has no Chat-only blocks
/// (Handoff or Shell), because a reload would delete them. In every other case, select it.
pub fn reimport_action(has_chat_only_blocks: bool, last_active_ms: Option<i64>, updated_ms: Option<i64>) -> Reimport {
    match updated_ms {
        Some(u) if !has_chat_only_blocks && !last_active_ms.is_some_and(|l| u <= l) => Reimport::Replace,
        _ => Reimport::Select,
    }
}

pub fn parse_updated_at(iso: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(iso).ok().map(|d| d.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn handoff_url_round_trips_awkward_paths() {
        let id = "7eb5d33a-8bd6-488f-88e3-37c8aae76432";
        for cwd in ["/Users/a/my project", "/tmp/a&b#c%d?e=f", "/Users/a/café/日本"] {
            let url = handoff_url(id, Path::new(cwd));
            assert!(url.starts_with("uk.co.degreat.chat://handoff?"));
            assert_eq!(
                parse_handoff_url(&url).unwrap(),
                HandoffRequest { session: id.into(), cwd: cwd.into() }
            );
        }
    }

    #[test]
    fn parse_rejects_bad_links() {
        let ok = "7eb5d33a-8bd6-488f-88e3-37c8aae76432";
        assert!(parse_handoff_url(&format!("chat://handoff?session={ok}&cwd=%2Ftmp")).is_err());
        assert!(parse_handoff_url(&format!("uk.co.degreat.chat://other?session={ok}&cwd=%2Ftmp")).is_err());
        assert!(parse_handoff_url("uk.co.degreat.chat://handoff?session=nope&cwd=%2Ftmp").is_err());
        assert!(parse_handoff_url(&format!("uk.co.degreat.chat://handoff?session={ok}&cwd=relative")).is_err());
        assert!(parse_handoff_url(&format!("uk.co.degreat.chat://handoff?session={ok}")).is_err());
    }

    #[test]
    fn match_project_prefers_exact_then_closest_ancestor_then_main_repo() {
        let projects = vec![
            (0, vec!["/r".into()]),
            (1, vec!["/r/app".into()]),
            (2, vec!["/w".into(), "/x".into()]),
        ];
        assert_eq!(match_project(&projects, Path::new("/r/app"), None), Some(1));
        assert_eq!(match_project(&projects, Path::new("/r/app/src"), None), Some(1));
        assert_eq!(match_project(&projects, Path::new("/x"), None), Some(2));
        assert_eq!(match_project(&projects, Path::new("/rx"), None), None);
        assert_eq!(match_project(&projects, Path::new("/tmp/wt"), Some(Path::new("/r"))), Some(0));
        assert_eq!(match_project(&projects, Path::new("/tmp/wt"), None), None);
    }

    #[test]
    fn reimport_selects_or_replaces() {
        assert_eq!(reimport_action(false, Some(100), Some(100)), Reimport::Select);
        assert_eq!(reimport_action(true, Some(100), None), Reimport::Select);
        assert_eq!(reimport_action(false, Some(100), Some(200)), Reimport::Replace);
        assert_eq!(reimport_action(true, Some(100), Some(200)), Reimport::Select);
        assert_eq!(reimport_action(false, None, Some(200)), Reimport::Replace);
    }

    #[test]
    fn parses_adapter_timestamps() {
        assert_eq!(parse_updated_at("1970-01-01T00:00:01.000Z"), Some(1000));
        assert_eq!(parse_updated_at("not a date"), None);
    }
}

static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static WAKER: Mutex<Option<UnboundedSender<()>>> = Mutex::new(None);

/// Links can arrive before the workspace exists: keep them, and wake the workspace if it is listening.
pub fn enqueue(urls: Vec<String>) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).extend(urls);
    if let Some(tx) = &*WAKER.lock().unwrap_or_else(|e| e.into_inner()) {
        let _ = tx.unbounded_send(());
    }
}

pub fn take_queued() -> Vec<String> {
    std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The newest workspace to listen gets the wakes.
pub fn set_waker(tx: UnboundedSender<()>) {
    *WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
}
