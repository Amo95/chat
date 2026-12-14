//! System notifications for threads that need a look while out of sight: a
//! turn that finished or failed, a permission to give, a question to answer.
//! Clicking one brings up its thread. Each thread holds at most one: a newer
//! one replaces it, and it is taken down once the thread is seen.
//!
//! macOS only lets an app bundle post them, so a bare `cargo run` binary
//! posts nothing.

use crate::settings::{NotificationKind, NotificationSound};
use futures::channel::mpsc::UnboundedReceiver;

/// Start posting, asking the user's leave the first time. Gives the threads
/// whose notification was clicked, or `None` when this build can't post.
pub fn init() -> Option<UnboundedReceiver<usize>> {
    #[cfg(all(target_os = "macos", not(test)))]
    return mac::init();
    #[cfg(any(not(target_os = "macos"), test))]
    None
}

/// Post `body` under `title` for `thread`, replacing any it already has.
pub fn post(thread: usize, kind: NotificationKind, title: &str, subtitle: &str, body: &str) {
    #[cfg(all(target_os = "macos", not(test)))]
    {
        let _ = kind;
        mac::post(thread, title, subtitle, body);
    }
    #[cfg(test)]
    test_log::record(thread, kind, title, subtitle, body);
    #[cfg(all(not(target_os = "macos"), not(test)))]
    let _ = (thread, kind, title, subtitle, body);
}

/// Play a discrete notification audio cue (`NSSound`), either an embedded studio
/// WAV chime or a macOS system sound, independent of whether the process is
/// running inside a signed `.app` bundle.
pub fn play_sound(sound: NotificationSound) {
    if sound == NotificationSound::None {
        return;
    }
    #[cfg(all(target_os = "macos", not(test)))]
    {
        if let Some(wav) = sound.embedded_wav() {
            mac::play_wav(wav);
        } else if let Some(name) = sound.system_name() {
            mac::play_sound(name);
        }
    }
    #[cfg(test)]
    test_log::record_sound(sound);
    #[cfg(all(not(target_os = "macos"), not(test)))]
    let _ = sound;
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostedNotification {
    pub thread: usize,
    pub kind: NotificationKind,
    pub title: String,
    pub subtitle: String,
    pub body: String,
}

#[cfg(test)]
pub fn take_posted_for_test() -> Vec<PostedNotification> {
    test_log::take()
}

#[cfg(test)]
pub fn take_sounds_for_test() -> Vec<NotificationSound> {
    test_log::take_sounds()
}

#[cfg(test)]
mod test_log {
    use super::{NotificationKind, NotificationSound, PostedNotification};
    use std::sync::Mutex;

    static POSTED: Mutex<Vec<PostedNotification>> = Mutex::new(Vec::new());
    static SOUNDS: Mutex<Vec<NotificationSound>> = Mutex::new(Vec::new());

    pub fn record(thread: usize, kind: NotificationKind, title: &str, subtitle: &str, body: &str) {
        if let Ok(mut log) = POSTED.lock() {
            log.push(PostedNotification {
                thread,
                kind,
                title: title.to_string(),
                subtitle: subtitle.to_string(),
                body: body.to_string(),
            });
        }
    }

    pub fn record_sound(sound: NotificationSound) {
        if let Ok(mut log) = SOUNDS.lock() {
            log.push(sound);
        }
    }

    pub fn take() -> Vec<PostedNotification> {
        POSTED.lock().map(|mut log| std::mem::take(&mut *log)).unwrap_or_default()
    }

    pub fn take_sounds() -> Vec<NotificationSound> {
        SOUNDS.lock().map(|mut log| std::mem::take(&mut *log)).unwrap_or_default()
    }
}

/// Take down `thread`'s notification, once it has been seen.
pub fn withdraw(thread: usize) {
    #[cfg(all(target_os = "macos", not(test)))]
    mac::withdraw(thread);
    #[cfg(any(not(target_os = "macos"), test))]
    let _ = thread;
}

/// A notification's text for a reply: its first lines, without markdown's
/// marks, cut to what a banner shows.
pub fn excerpt(text: &str) -> String {
    const MAX: usize = 180;
    let mut out = String::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("```")) {
        let line = line.trim_start_matches(['#', '>', '-', '*', ' ']);
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&line.replace("**", "").replace('`', ""));
        if out.chars().count() > MAX {
            break;
        }
    }
    if out.chars().count() > MAX {
        out = out.chars().take(MAX - 1).collect::<String>().trim_end().to_string() + "…";
    }
    out
}

#[cfg(all(target_os = "macos", not(test)))]
fn identifier(thread: usize) -> String {
    format!("thread-{thread}")
}

#[cfg(all(target_os = "macos", not(test)))]
#[allow(unexpected_cfgs)] // objc's macros test cfgs of their own.
mod mac {
    use block::{Block, ConcreteBlock};
    use cocoa::base::{id, nil};
    use cocoa::foundation::{NSAutoreleasePool, NSString};
    use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
    use objc::declare::ClassDecl;
    use objc::runtime::{BOOL, Class, Object, Protocol, Sel};
    use objc::{msg_send, sel, sel_impl};
    use std::sync::{Mutex, OnceLock};

    #[link(name = "UserNotifications", kind = "framework")]
    unsafe extern "C" {}

    /// Where clicks go; set once posting is possible.
    static CLICKS: OnceLock<Mutex<UnboundedSender<usize>>> = OnceLock::new();

    // UNAuthorizationOptions and UNNotificationPresentationOptions.
    const BADGE: usize = 1 << 0;
    const SOUND: usize = 1 << 1;
    const ALERT: usize = 1 << 2;
    const LIST: usize = 1 << 3;
    const BANNER: usize = 1 << 4;

    fn center() -> Option<id> {
        CLICKS.get()?;
        let class = Class::get("UNUserNotificationCenter")?;
        // SAFETY: only reached once `init` found the app bundle the center needs.
        let center: id = unsafe { msg_send![class, currentNotificationCenter] };
        (center != nil).then_some(center)
    }

    pub fn init() -> Option<UnboundedReceiver<usize>> {
        if CLICKS.get().is_some() {
            return None;
        }
        // SAFETY: plain Foundation and UserNotifications calls on the main
        // thread; the delegate is leaked, since the center only holds it weakly.
        unsafe {
            let pool = NSAutoreleasePool::new(nil);
            // Without a bundle the center throws, and there'd be no app to name.
            let bundle: id = msg_send![objc::class!(NSBundle), mainBundle];
            let name: id = msg_send![bundle, bundleIdentifier];
            let center_class = Class::get("UNUserNotificationCenter");
            if name == nil || center_class.is_none() {
                pool.drain();
                return None;
            }
            let (tx, rx) = unbounded();
            let _ = CLICKS.set(Mutex::new(tx));
            let center: id = msg_send![center_class.unwrap(), currentNotificationCenter];
            let delegate: id = msg_send![delegate_class(), new];
            let _: () = msg_send![center, setDelegate: delegate];
            let asked = ConcreteBlock::new(|_granted: BOOL, _error: id| {}).copy();
            let _: () = msg_send![center, requestAuthorizationWithOptions: ALERT | SOUND | BADGE completionHandler: &*asked];
            pool.drain();
            Some(rx)
        }
    }

    fn delegate_class() -> &'static Class {
        const NAME: &str = "ChatNotificationDelegate";
        if let Some(class) = Class::get(NAME) {
            return class;
        }
        let mut decl = ClassDecl::new(NAME, objc::class!(NSObject)).expect("notification delegate class");
        if let Some(protocol) = Protocol::get("UNUserNotificationCenterDelegate") {
            decl.add_protocol(protocol);
        }
        // SAFETY: the signatures match the delegate methods they stand for.
        unsafe {
            decl.add_method(
                sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:),
                will_present as extern "C" fn(&Object, Sel, id, id, id),
            );
            decl.add_method(
                sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
                did_receive as extern "C" fn(&Object, Sel, id, id, id),
            );
        }
        decl.register()
    }

    /// While Chat is active in front, in-app toast cards handle the live visual
    /// popup, so keep the system delivery quiet in Notification Center (`LIST`)
    /// without stacking a duplicate OS banner or double-playing sound.
    extern "C" fn will_present(_: &Object, _: Sel, _center: id, _notification: id, handler: id) {
        // SAFETY: the system passes a `void (^)(UNNotificationPresentationOptions)`.
        unsafe {
            let active: BOOL = if let Some(app_class) = Class::get("NSApplication") {
                let app: id = msg_send![app_class, sharedApplication];
                if app != nil {
                    msg_send![app, isActive]
                } else {
                    objc::runtime::NO
                }
            } else {
                objc::runtime::NO
            };
            let opts = if active != objc::runtime::NO {
                LIST
            } else {
                BANNER | LIST
            };
            (*(handler as *mut Block<(usize,), ()>)).call((opts,));
        }
    }

    extern "C" fn did_receive(_: &Object, _: Sel, _center: id, response: id, handler: id) {
        // SAFETY: a UNNotificationResponse, and a `void (^)(void)` to call when done.
        unsafe {
            let notification: id = msg_send![response, notification];
            let request: id = msg_send![notification, request];
            let ident: id = msg_send![request, identifier];
            let utf8 = ident.UTF8String();
            if !utf8.is_null() {
                let ident = std::ffi::CStr::from_ptr(utf8).to_string_lossy();
                if let Some(thread) = ident.strip_prefix("thread-").and_then(|n| n.parse().ok())
                    && let Some(clicks) = CLICKS.get()
                    && let Ok(clicks) = clicks.lock()
                {
                    let _ = clicks.unbounded_send(thread);
                }
            }
            (*(handler as *mut Block<(), ()>)).call(());
        }
    }

    fn string(text: &str) -> id {
        // SAFETY: an autoreleased copy, used within the caller's pool.
        unsafe { NSString::alloc(nil).init_str(text).autorelease() }
    }

    pub fn post(thread: usize, title: &str, subtitle: &str, body: &str) {
        let Some(center) = center() else { return };
        // SAFETY: as for `init`; `content` is released after the request copies it.
        unsafe {
            let pool = NSAutoreleasePool::new(nil);
            let content: id = msg_send![objc::class!(UNMutableNotificationContent), new];
            let _: () = msg_send![content, setTitle: string(title)];
            if !subtitle.is_empty() {
                let _: () = msg_send![content, setSubtitle: string(subtitle)];
            }
            let _: () = msg_send![content, setBody: string(body)];
            let ident = string(&super::identifier(thread));
            let _: () = msg_send![content, setThreadIdentifier: ident];
            let request: id = msg_send![objc::class!(UNNotificationRequest),
                requestWithIdentifier: ident content: content trigger: nil];
            let _: () = msg_send![center, addNotificationRequest: request withCompletionHandler: nil];
            let _: () = msg_send![content, release];
            pool.drain();
        }
    }

    pub fn play_wav(bytes: &'static [u8]) {
        use std::collections::HashMap;
        use std::ffi::c_void;

        static CACHED: OnceLock<Mutex<HashMap<usize, usize>>> = OnceLock::new();
        let Some(sound_class) = Class::get("NSSound") else {
            return;
        };
        let Some(data_class) = Class::get("NSData") else {
            return;
        };
        let key = bytes.as_ptr() as usize;
        // SAFETY: `bytes` is `'static`, so `NSData` wraps it without copying or freeing;
        // each `NSSound` is retained once in `CACHED` and restarted cleanly via `stop` + `play`.
        unsafe {
            let pool = NSAutoreleasePool::new(nil);
            let cache = CACHED.get_or_init(|| Mutex::new(HashMap::new()));
            let sound: id = if let Ok(mut map) = cache.lock() {
                if let Some(&ptr) = map.get(&key) {
                    ptr as id
                } else {
                    let data: id = msg_send![
                        data_class,
                        dataWithBytesNoCopy: bytes.as_ptr() as *mut c_void
                        length: bytes.len()
                        freeWhenDone: objc::runtime::NO
                    ];
                    if data == nil {
                        pool.drain();
                        return;
                    }
                    let alloc: id = msg_send![sound_class, alloc];
                    let created: id = msg_send![alloc, initWithData: data];
                    if created != nil {
                        map.insert(key, created as usize);
                    }
                    created
                }
            } else {
                nil
            };
            if sound != nil {
                let _: () = msg_send![sound, stop];
                let _: BOOL = msg_send![sound, play];
            }
            pool.drain();
        }
    }

    pub fn play_sound(name: &str) {
        let Some(sound_class) = Class::get("NSSound") else {
            return;
        };
        // SAFETY: `+[NSSound soundNamed:]` resolves and caches standard system
        // sounds from `/System/Library/Sounds`; `stop` then `play` restarts cleanly.
        unsafe {
            let pool = NSAutoreleasePool::new(nil);
            let sound: id = msg_send![sound_class, soundNamed: string(name)];
            if sound != nil {
                let _: () = msg_send![sound, stop];
                let _: BOOL = msg_send![sound, play];
            }
            pool.drain();
        }
    }

    pub fn withdraw(thread: usize) {
        let Some(center) = center() else { return };
        // SAFETY: as for `post`.
        unsafe {
            let pool = NSAutoreleasePool::new(nil);
            let ids: id = msg_send![objc::class!(NSArray), arrayWithObject: string(&super::identifier(thread))];
            let _: () = msg_send![center, removeDeliveredNotificationsWithIdentifiers: ids];
            pool.drain();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpts_read_as_plain_text() {
        assert_eq!(excerpt("## Done\n\n- Fixed **the** `bug`\n```rust\nfn x() {}\n```"), "Done Fixed the bug fn x() {}");
        let long = "word ".repeat(100);
        let cut = excerpt(&long);
        assert!(cut.ends_with('…') && cut.chars().count() <= 180);
    }

    #[test]
    fn sound_presets_resolve_to_audio() {
        assert_eq!(NotificationSound::None.embedded_wav(), None);
        assert_eq!(NotificationSound::None.system_name(), None);
        for sound in NotificationSound::ALL {
            if sound != NotificationSound::None {
                let has_audio = sound.embedded_wav().is_some() || sound.system_name().is_some();
                assert!(has_audio, "{sound:?} must provide embedded WAV or system sound");
            }
        }
        for sound in NotificationSound::STUDIO {
            let wav = sound.embedded_wav().expect("studio sound must embed WAV");
            assert!(wav.starts_with(b"RIFF"), "{sound:?} must be a valid RIFF WAV");
        }
        assert_eq!(NotificationKind::Done.default_sound(), NotificationSound::Bloom);
        assert_eq!(NotificationKind::Attention.default_sound(), NotificationSound::Pulse);
        assert_eq!(NotificationKind::Error.default_sound(), NotificationSound::Ember);
    }
}
