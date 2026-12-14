//! Paced streaming text for the live assistant reply: words arrive at a steady
//! pace and each one fades in, instead of chunks popping in as they land.
//! Adapted from Monocode reveal.rs (MIT)
//!
//! A 90 chars/sec floor, a 220ms catch-up on any backlog, a 150ms hold on a
//! partial trailing word, commits at most every 30ms, and up to a 320ms
//! opacity fade per committed group of words. Only the newest streaming block
//! has state here; history renders instantly and never touches it.
use gpui::SharedString;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ops::Range,
    time::{Duration, Instant},
};

pub(super) const WORD_FADE: Duration = Duration::from_millis(320);
/// How often newly paced text is committed to the screen.
const COMMIT: Duration = Duration::from_millis(30);
/// Characters per second the reveal never falls below.
const FLOOR_CPS: f64 = 90.;
/// Time constant for catching up with a backlog.
const CATCH_UP_SECS: f64 = 0.22;
/// How long a partial trailing word waits for the rest of it.
const PARTIAL_HOLD: Duration = Duration::from_millis(150);
/// A block first seen with more text than this shows that text at once: it
/// was already on screen, or the thread was opened mid-reply.
const FRESH_BYTES: usize = 64;
/// Live blocks tracked at once (split panes may each stream one).
const MAX_LIVE: usize = 4;

struct FadeGroup {
    words: Range<usize>,
    born: Instant,
    duration: Duration,
    opacity: f32,
}

/// Only the short, still-fading suffix needs timing data. Words committed
/// together share a timestamp and one easing calculation per frame.
#[derive(Default)]
pub(super) struct WordFades {
    groups: VecDeque<FadeGroup>,
    words: usize,
}

impl WordFades {
    pub(super) fn advance(&mut self, now: Instant) {
        self.groups
            .retain(|group| now.saturating_duration_since(group.born) < group.duration);
        for group in &mut self.groups {
            let t = now.saturating_duration_since(group.born).as_secs_f32()
                / group.duration.as_secs_f32();
            group.opacity = crate::motion::cubic_bezier(0., 0., 0.58, 1., t);
        }
    }

    fn append(&mut self, count: usize, now: Instant, duration: Duration, animate: bool) {
        self.advance(now);
        if count < self.words {
            self.groups.retain(|group| group.words.start < count);
            if let Some(group) = self.groups.back_mut() {
                group.words.end = group.words.end.min(count);
            }
        } else if animate && count > self.words {
            self.groups.push_back(FadeGroup {
                words: self.words..count,
                born: now,
                duration,
                opacity: 0.,
            });
        }
        self.words = count;
    }

    #[cfg(test)]
    fn opacity(&self, word: usize) -> f32 {
        self.groups
            .get(self.groups.partition_point(|group| group.words.end <= word))
            .filter(|group| group.words.contains(&word))
            .map_or(1., |group| group.opacity)
    }

    fn active(&self, now: Instant) -> bool {
        self.groups
            .iter()
            .any(|group| now.saturating_duration_since(group.born) < group.duration)
    }

    /// What the renderer needs this frame. Words it has not reported yet are
    /// about to start fading, so they draw fully transparent.
    fn snapshot(&self) -> Fade {
        Fade {
            known: self.words,
            groups: self
                .groups
                .iter()
                .map(|group| (group.words.clone(), group.opacity))
                .collect(),
        }
    }
}

/// Per-word opacity for one rendered frame of a revealing block. Words are
/// counted in rendered order: maximal runs of non-whitespace text.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Fade {
    known: usize,
    groups: Vec<(Range<usize>, f32)>,
}

impl Fade {
    #[cfg(test)]
    pub(crate) fn new(known: usize, groups: Vec<(Range<usize>, f32)>) -> Self {
        Self { known, groups }
    }

    pub(crate) fn opacity(&self, word: usize) -> f32 {
        if word >= self.known {
            return 0.;
        }
        self.groups
            .get(self.groups.partition_point(|(words, _)| words.end <= word))
            .filter(|(words, _)| words.contains(&word))
            .map_or(1., |(_, opacity)| *opacity)
    }
}

pub(super) struct PacedText {
    target: String,
    shown: usize,
    position: f64,
    last: Instant,
    burst: Instant,
    gap_ms: f64,
    skip_fade: bool,
    fades: WordFades,
}

impl PacedText {
    /// Start pacing `text`, with its first `shown` bytes already on screen.
    pub(super) fn new(text: &str, shown: usize, now: Instant) -> Self {
        let mut shown = shown.min(text.len());
        while !text.is_char_boundary(shown) {
            shown += 1;
        }
        Self {
            target: text.into(),
            shown,
            position: shown as f64,
            last: now,
            burst: now,
            gap_ms: 160.,
            // Text already on screen is not replayed.
            skip_fade: shown > 0,
            fades: WordFades::default(),
        }
    }

    pub(super) fn update(&mut self, text: &str, now: Instant) {
        if self.target == text {
            return;
        }
        if !text.starts_with(&self.target) {
            // Rewritten rather than extended: show it as it is now.
            self.target = text.into();
            self.settle();
            return;
        }
        self.gap_ms = self.gap_ms * 0.7
            + (now.saturating_duration_since(self.burst).as_secs_f64() * 1000.).min(1000.) * 0.3;
        self.target.push_str(&text[self.target.len()..]);
        self.burst = now;
    }

    pub(super) fn text(&self) -> &str {
        &self.target[..self.shown]
    }

    pub(super) fn behind(&self) -> bool {
        self.shown < self.target.len()
    }

    /// Advance the reveal. Returns whether more text is now shown.
    pub(super) fn step(&mut self, now: Instant, streaming: bool) -> bool {
        if !self.behind() || now.saturating_duration_since(self.last) < COMMIT {
            return false;
        }
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        let len = self.target.len() as f64;
        let backlog = len - self.position;
        self.position = (self.position
            + (FLOOR_CPS * dt).max(backlog * (1. - (-dt / CATCH_UP_SECS).exp())))
        .min(len);
        let mut at = (self.position.ceil() as usize).min(self.target.len());
        while at < self.target.len() && !self.target.is_char_boundary(at) {
            at += 1;
        }
        // Only whole words are committed; the last one waits briefly for more.
        let end = self.target[at..]
            .char_indices()
            .find(|(_, c)| c.is_whitespace())
            .map(|(i, _)| at + i)
            .unwrap_or_else(|| {
                if !streaming || now.saturating_duration_since(self.burst) >= PARTIAL_HOLD {
                    self.target.len()
                } else {
                    self.target
                        .char_indices()
                        .rev()
                        .find(|(_, c)| c.is_whitespace())
                        .map_or(0, |(i, c)| i + c.len_utf8())
                }
            });
        if end > self.shown {
            self.shown = end;
            return true;
        }
        false
    }

    /// Record how many words the renderer drew, fading in any new ones.
    pub(super) fn words(&mut self, count: usize, now: Instant) {
        let duration =
            Duration::from_secs_f64((self.gap_ms * 0.003).clamp(0.12, WORD_FADE.as_secs_f64()));
        self.fades.append(count, now, duration, !self.skip_fade);
        self.skip_fade = false;
    }

    pub(super) fn active(&self, now: Instant) -> bool {
        self.behind() || self.fades.active(now)
    }

    pub(super) fn settle(&mut self) {
        self.shown = self.target.len();
        self.position = self.shown as f64;
        self.fades.groups.clear();
        self.skip_fade = true;
    }
}

struct Live {
    key: SharedString,
    paced: PacedText,
}

thread_local! {
    static LIVE: RefCell<Vec<Live>> = const { RefCell::new(Vec::new()) };
    /// Tests see final text at once unless they opt in.
    static FORCE: Cell<bool> = const { Cell::new(false) };
}

/// Whether text reveals at a pace. Off for reduced motion, and in tests so
/// transcript assertions see the streamed text straight away.
fn enabled() -> bool {
    if cfg!(test) && !FORCE.with(Cell::get) {
        return false;
    }
    !crate::motion::reduced()
}

#[cfg(test)]
pub(super) fn force_for_test(on: bool) {
    FORCE.with(|force| force.set(on));
    LIVE.with_borrow_mut(Vec::clear);
}

/// One frame of a revealing block: the text to draw and how to fade it.
pub(super) struct Frame {
    pub text: String,
    pub fade: Fade,
}

/// Pace `text` for the block rendered under `key`. `None` means draw the text
/// as it is, with no animation: history, reduced motion, or a reveal that
/// has finished. `streaming` is whether the block is still receiving text.
pub(super) fn frame(key: &SharedString, text: &str, streaming: bool, now: Instant) -> Option<Frame> {
    LIVE.with_borrow_mut(|live| {
        let found = live.iter().position(|entry| entry.key == *key);
        if found.is_none() && !streaming {
            return None;
        }
        if !enabled() {
            live.clear();
            return None;
        }
        let index = match found {
            Some(index) => index,
            None => {
                if live.len() >= MAX_LIVE {
                    live.remove(0);
                }
                let shown = if text.len() <= FRESH_BYTES { 0 } else { text.len() };
                live.push(Live {
                    key: key.clone(),
                    paced: PacedText::new(text, shown, now),
                });
                live.len() - 1
            }
        };
        let paced = &mut live[index].paced;
        paced.update(text, now);
        paced.step(now, streaming);
        paced.fades.advance(now);
        if !streaming && !paced.active(now) {
            live.remove(index);
            return None;
        }
        Some(Frame {
            text: paced.text().to_string(),
            fade: paced.fades.snapshot(),
        })
    })
}

/// Report the words drawn for `key` this frame. Returns whether the block is
/// still revealing or fading and so needs another animation frame.
pub(super) fn drew(key: &SharedString, words: usize, now: Instant) -> bool {
    LIVE.with_borrow_mut(|live| {
        let Some(entry) = live.iter_mut().find(|entry| entry.key == *key) else {
            return false;
        };
        entry.paced.words(words, now);
        entry.paced.active(now)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn fade_state_tracks_active_groups_instead_of_all_words() {
        let now = Instant::now();
        let mut fades = WordFades::default();
        for n in 1..=500 {
            fades.append(n * 200, now + ms(n as u64 * 33), WORD_FADE, true);
            assert!(fades.groups.len() <= 10);
        }
        assert_eq!(fades.words, 100_000);
        assert_eq!(fades.opacity(0), 1.);
        let end = now + Duration::from_secs(18);
        fades.advance(end);
        assert!(fades.groups.is_empty());
        fades.append(100_002, end, WORD_FADE, true);
        assert_eq!(fades.groups.len(), 1);
        assert_eq!(fades.groups[0].words, 100_000..100_002);
    }

    #[test]
    fn settling_never_replays_old_words_and_cadence_is_bounded() {
        let now = Instant::now();
        let mut text = PacedText::new("one two", 0, now);
        text.words(2, now);
        text.settle();
        text.words(2, now);
        assert!(text.fades.groups.is_empty());
        text.update("one two three", now + ms(20));
        text.words(3, now + ms(20));
        assert_eq!(text.fades.groups[0].words, 2..3);
        let duration = text.fades.groups[0].duration;
        assert!((ms(120)..=WORD_FADE).contains(&duration));
        text.update("one two three four", now + Duration::from_secs(2));
        text.words(4, now + Duration::from_secs(2));
        assert_eq!(text.fades.groups[0].duration, WORD_FADE);
    }

    #[test]
    fn reveals_at_least_ninety_chars_per_second_in_whole_words() {
        let now = Instant::now();
        let words = "word ".repeat(40);
        let mut text = PacedText::new("", 0, now);
        text.update(&words, now);
        // Commits are at most every 30ms.
        assert!(!text.step(now + ms(10), true));
        assert!(text.step(now + ms(100), true));
        let shown = text.text().len();
        assert!(shown >= 9, "the 90 cps floor reveals at least 9 bytes in 100ms, got {shown}");
        assert!(text.text().ends_with("word"), "only whole words: {:?}", text.text());
        assert!(text.behind());
    }

    #[test]
    fn catches_up_with_a_backlog_within_a_few_time_constants() {
        let now = Instant::now();
        let long = "lorem ipsum ".repeat(500);
        let mut text = PacedText::new("", 0, now);
        text.update(&long, now);
        let mut at = now;
        for _ in 0..60 {
            at += ms(33);
            text.step(at, false);
        }
        // ~2s at 90 cps alone would be ~180 bytes of 6000.
        assert!(!text.behind(), "a 6000 byte backlog clears in about a second");
        let mut text = PacedText::new("", 0, now);
        text.update(&long, now);
        text.step(now + ms(220), true);
        let shown = text.text().len() as f64;
        assert!(shown > long.len() as f64 * 0.55, "one time constant covers ~63%: {shown}");
    }

    #[test]
    fn a_partial_trailing_word_waits_then_shows() {
        let now = Instant::now();
        let mut text = PacedText::new("", 0, now);
        text.update("Hello wor", now);
        text.step(now + ms(100), true);
        assert_eq!(text.text(), "Hello ");
        // No more text arrives: after the hold the partial word shows.
        text.step(now + ms(160), true);
        assert_eq!(text.text(), "Hello wor");
        // Once streaming ends nothing is held back.
        let mut text = PacedText::new("", 0, now);
        text.update("Hi there", now);
        text.step(now + ms(100), false);
        assert_eq!(text.text(), "Hi there");
    }

    #[test]
    fn text_already_on_screen_is_not_replayed() {
        let now = Instant::now();
        let mut text = PacedText::new("already here", 12, now);
        assert!(!text.behind());
        text.words(2, now);
        assert!(text.fades.groups.is_empty());
        assert!(!text.active(now));
        text.update("already here and more", now + ms(40));
        text.step(now + ms(80), false);
        text.words(4, now + ms(80));
        assert_eq!(text.fades.groups[0].words, 2..4);
    }

    #[test]
    fn rewritten_text_settles_instead_of_replaying() {
        let now = Instant::now();
        let mut text = PacedText::new("first", 0, now);
        text.update("other words", now + ms(10));
        assert_eq!(text.text(), "other words");
        text.words(2, now + ms(10));
        assert!(!text.active(now + ms(10)));
    }

    #[test]
    fn multibyte_text_is_split_on_char_boundaries() {
        let now = Instant::now();
        let mut text = PacedText::new("", 0, now);
        text.update("héllo wörld ünïcödé", now);
        let mut at = now;
        while text.behind() {
            at += ms(31);
            text.step(at, false);
            let _ = text.text();
        }
        assert_eq!(text.text(), "héllo wörld ünïcödé");
    }

    #[test]
    fn unknown_words_are_transparent_until_reported() {
        let now = Instant::now();
        let mut fades = WordFades::default();
        fades.append(3, now, WORD_FADE, false);
        let snapshot = fades.snapshot();
        assert_eq!(snapshot.opacity(2), 1.);
        assert_eq!(snapshot.opacity(3), 0.);
        fades.append(5, now, WORD_FADE, true);
        fades.advance(now + ms(160));
        let mid = fades.snapshot().opacity(4);
        assert!(mid > 0. && mid < 1., "halfway through the fade: {mid}");
        fades.advance(now + WORD_FADE);
        assert_eq!(fades.snapshot().opacity(4), 1.);
    }

    #[test]
    fn live_frames_animate_only_the_streaming_block_and_then_stop() {
        force_for_test(true);
        if crate::motion::reduced() {
            force_for_test(false);
            return;
        }
        let key = SharedString::from("md-test-live");
        let now = Instant::now();
        // History is never tracked.
        assert!(frame(&SharedString::from("md-test-old"), "done", false, now).is_none());
        let first = frame(&key, "Hello", true, now).expect("a streaming block reveals");
        assert_eq!(first.text, "");
        assert!(drew(&key, 0, now));
        let next = frame(&key, "Hello there friend", true, now + ms(100)).unwrap();
        assert_eq!(next.text, "Hello there");
        assert_eq!(next.fade.opacity(0), 0., "a new word starts transparent");
        assert!(drew(&key, 2, now + ms(100)));
        // Streaming ends: the reveal finishes, the fades end, and the frames stop.
        let mut at = now + ms(100);
        let mut last = None;
        for _ in 0..40 {
            at += ms(33);
            match frame(&key, "Hello there friend", false, at) {
                Some(frame) => {
                    last = Some(frame.text.clone());
                    drew(&key, frame.text.split_whitespace().count(), at);
                }
                None => break,
            }
        }
        assert_eq!(last.as_deref(), Some("Hello there friend"));
        assert!(frame(&key, "Hello there friend", false, at + WORD_FADE).is_none());
        assert!(!drew(&key, 3, at + WORD_FADE));
        force_for_test(false);
    }
}
