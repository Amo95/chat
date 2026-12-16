//! Composer card, context shelf, queue tray, attachment/image handling, and mentions.
use super::chat::{CHAT_DROP, COLUMN, choices, middle_truncate};
use super::ui::*;
use super::*;
use crate::{
    icons::Glyph,
    menu::{Entry, Item},
};
use gpui_component::{Icon, IconName, input::Input, tooltip::Tooltip};

/// A queued message being dragged to a new place in the queue.
#[derive(Clone)]
struct DraggedQueued {
    id: u64,
    text: String,
}

impl Render for DraggedQueued {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = crate::theme::palette(cx);
        row()
            .opacity(0.9)
            .max_w(px(360.))
            .px_3()
            .py_1()
            .gap_2()
            .rounded(px(8.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .text_color(rgb(colors.text))
            .child(icon(IconName::Menu).size(px(13.)))
            .child(div().truncate().child(self.text.clone()))
    }
}

fn dropped_paths(paths: &[PathBuf], root: Option<&Path>, mentions: &mut Vec<FileMention>, window: &Window) -> String {
    let added = paths
        .iter()
        .map(|path| super::mentions::fit(super::mentions::path_mention(path, root), window))
        .collect::<Vec<_>>();
    let mut text = added.iter().map(|mention| mention.token.as_str()).collect::<Vec<_>>().join(" ");
    mentions.extend(added);
    if !text.is_empty() {
        text.push(' ');
    }
    text
}

fn option(colors: Palette, id: &'static str, glyph: impl Into<Icon>, text: impl Into<SharedString>, tip: &'static str) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(26.))
        .max_w(px(200.))
        .px(px(8.))
        .gap(px(5.))
        .rounded(px(7.))
        .text_size(px(crate::theme::scaled_ui(12.)))
        .text_color(rgb(colors.muted))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
        .active(|s| s.pt(px(1.)).opacity(0.85))
        .child(icon(glyph).size(px(13.)))
        .child(div().truncate().child(text.into()))
        .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
}

/// Maximum width or height (in pixels) for stored chat image attachments.
const MAX_ATTACHMENT_IMAGE_DIM: u32 = 1280;

/// Minimum encoded byte size before non-JPEG images within dimension bounds are
/// checked for lossless/JPEG size optimization.
const OPTIMIZE_LARGE_IMAGE_BYTES: usize = 256 * 1024;

/// JPEG quality used when re-encoding opaque image attachments.
const ATTACHMENT_JPEG_QUALITY: u8 = 85;

/// Returns `true` when `img` has an alpha channel with any non-opaque pixel.
fn has_transparency(img: &image::DynamicImage) -> bool {
    if !img.color().has_alpha() {
        return false;
    }
    if let Some(rgba) = img.as_rgba8() {
        return rgba.pixels().any(|p| p.0[3] < 255);
    }
    img.to_rgba8().pixels().any(|p| p.0[3] < 255)
}

/// Encode `img` as PNG, or as quality-85 JPEG when opaque and smaller than PNG.
fn encode_optimal_image(img: &image::DynamicImage) -> Option<(Vec<u8>, &'static str)> {
    let mut png_out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png_out, image::ImageFormat::Png).ok()?;
    let png_bytes = png_out.into_inner();
    if has_transparency(img) {
        return Some((png_bytes, "png"));
    }
    let owned_rgb;
    let rgb = match img.as_rgb8() {
        Some(rgb) => rgb,
        None => {
            owned_rgb = img.to_rgb8();
            &owned_rgb
        }
    };
    let mut jpg_out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg_out, ATTACHMENT_JPEG_QUALITY);
    if rgb.write_with_encoder(encoder).is_ok() && jpg_out.len() < png_bytes.len() {
        return Some((jpg_out, "jpg"));
    }
    Some((png_bytes, "png"))
}

/// Downscale an encoded image to fit within `max_dim`×`max_dim` (preserving aspect
/// ratio) and re-encode as JPEG (if opaque and smaller) or PNG. Returns `None` if
/// decoding/encoding fails or the image is already within bounds.
fn downscale_image_bytes(bytes: &[u8], max_dim: u32) -> Option<(Vec<u8>, &'static str)> {
    if max_dim == 0 {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    if img.width() <= max_dim && img.height() <= max_dim {
        return None;
    }
    let resized = img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle);
    encode_optimal_image(&resized)
}

fn store_attachment_image(bytes: &[u8], ext: &str) -> Option<PathBuf> {
    if let Some((resized, out_ext)) = downscale_image_bytes(bytes, MAX_ATTACHMENT_IMAGE_DIM) {
        return crate::agent::store_image(&resized, out_ext);
    }
    if bytes.len() > OPTIMIZE_LARGE_IMAGE_BYTES
        && !matches!(ext, "jpg" | "jpeg" | "gif" | "webp")
        && let Ok(img) = image::load_from_memory(bytes)
        && let Some((optimized, out_ext)) = encode_optimal_image(&img)
        && optimized.len() < bytes.len()
    {
        return crate::agent::store_image(&optimized, out_ext);
    }
    crate::agent::store_image(bytes, ext)
}

/// Minimum draft byte size before showing a large-paste token warning pill in the composer shelf.
const LARGE_DRAFT_BYTES: usize = 12_000;

fn composer_usage_color(colors: Palette, usage_pct: Option<u64>) -> u32 {
    match usage_pct.map(|pct| super::context_meter::tone(pct as f32 / 100.)) {
        Some(super::context_meter::Tone::Red) => colors.red,
        Some(super::context_meter::Tone::Amber) => colors.amber,
        _ => colors.muted,
    }
}

fn large_draft_est_tokens(bytes: usize) -> Option<u64> {
    (bytes >= LARGE_DRAFT_BYTES).then(|| crate::model::est_tokens_bytes(bytes as u64))
}

/// Shorten a model display name for the compact unified composer pill.
fn short_model_name(name: &str) -> String {
    let trimmed = name
        .trim()
        .strip_suffix(" (default)")
        .unwrap_or(name.trim());
    let compact = if trimmed.chars().count() > 20 {
        trimmed.strip_prefix("Claude ").unwrap_or(trimmed)
    } else {
        trimmed
    };
    middle_truncate(compact, 22)
}

impl Workspace {
    /// Store an image file in Chat's images folder when possible so it stays
    /// available to the agent and transcript, then append it to the composer strip.
    fn attach_image_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let label = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| "png".to_string());
        let stored = std::fs::metadata(path)
            .ok()
            .filter(|m| m.is_file() && m.len() <= 32 * 1024 * 1024)
            .and_then(|_| std::fs::read(path).ok())
            .and_then(|bytes| store_attachment_image(&bytes, &ext))
            .unwrap_or_else(|| path.to_path_buf());
        self.activate_pending_draft(window, cx);
        self.composer_images.push(ImageAttachment { path: stored, label });
        self.composer.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Dropped or pasted files and folders: images go to the numbered tile strip
    /// above the prompt; other files go inline as chips at the caret.
    pub(super) fn insert_dropped_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        self.activate_pending_draft(window, cx);
        let mut other_paths = Vec::new();
        for path in paths {
            match media::kind(path) {
                Some(media::Kind::Image) => self.attach_image_path(path, window, cx),
                Some(media::Kind::Still) => {
                    if let Some(rendered) = media::still(path) {
                        let label = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into_owned();
                        let stored = std::fs::read(&rendered)
                            .ok()
                            .and_then(|bytes| store_attachment_image(&bytes, "png"))
                            .unwrap_or(rendered);
                        self.composer_images.push(ImageAttachment { path: stored, label });
                        self.composer.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    } else {
                        other_paths.push(path.clone());
                    }
                }
                _ => other_paths.push(path.clone()),
            }
        }
        if other_paths.is_empty() {
            return;
        }
        let root = self.current_project().path.as_deref();
        let text = dropped_paths(&other_paths, root, &mut self.file_mentions.borrow_mut(), window);
        if text.is_empty() {
            return;
        }
        self.composer.update(cx, |input, cx| {
            // No range means the active selection, or the caret when it is empty.
            input.replace_text_in_range(None, &text, window, cx);
            input.focus(window, cx);
        });
    }

    /// Files copied in Finder go into the message (images to the tile strip,
    /// other files as chips). An image on the clipboard goes into the tile strip,
    /// unless the text beside it is what was meant.
    fn paste_image(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let files = crate::pasteboard::files();
        if !files.is_empty() {
            self.insert_dropped_paths(&files, window, cx);
            return true;
        }
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if text.as_deref().is_some_and(crate::pasteboard::prefers_text) {
            return false;
        }
        let Some(path) = crate::pasteboard::image(cx).and_then(|(bytes, ext)| store_attachment_image(&bytes, ext)) else {
            return false;
        };
        self.activate_pending_draft(window, cx);
        self.composer_images.push(ImageAttachment {
            path,
            label: "Pasted image".into(),
        });
        self.composer.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
        true
    }

    /// Put a snippet's chip at the composer's caret, on the chat tab.
    pub(super) fn insert_mention(&mut self, added: FileMention, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_pending_draft(window, cx);
        // Every mention token has its own invisible identity, so same-label
        // snippets and files keep their clean labels without swapping payloads.
        let added = super::mentions::fit(added, window);
        let token = format!("{} ", added.token);
        self.file_mentions.borrow_mut().push(added);
        self.active = 0;
        self.composer.update(cx, |input, cx| {
            input.replace_text_in_range(None, &token, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// ⌘ ⇧ L: add the selected lines of a file or diff, or else the transcript's
    /// selected text, to the message being written.
    pub(super) fn add_to_chat(&mut self, _: &AddToChat, window: &mut Window, cx: &mut Context<Self>) {
        let added = match self.line_selection.take().or_else(|| self.code_text_lines()) {
            Some(lines) => self.lines_mention(&lines),
            None => self.selection.borrow().text().filter(|t| !t.trim().is_empty()).map(|t| super::mentions::quote_mention(&t)),
        };
        self.selection.borrow_mut().clear();
        self.code_text.borrow_mut().clear();
        match added {
            Some(added) => self.insert_mention(added, window, cx),
            None => cx.notify(),
        }
    }

    /// The floating "Add to chat" button over a selection.
    pub(super) fn add_to_chat_button(&self, id: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = palette(cx);
        row()
            .id(id)
            .occlude()
            .h(px(26.))
            .px_2()
            .gap_2()
            .rounded(px(6.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .shadow_md()
            .cursor_pointer()
            .font_family(crate::theme::ui_font())
            .text_size(px(crate::theme::scaled_ui(12.)))
            .hover(|s| s.bg(rgb(colors.hover)))
            .child(icon(IconName::Plus).size(px(12.)))
            .child("Add to chat")
            .child(div().text_color(rgb(colors.quiet)).child("⌘ ⇧ L"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|s, _, window, cx| s.add_to_chat(&AddToChat, window, cx)))
    }

    /// Open a native file picker to attach files or folders to the active draft.
    fn pick_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Attach to message".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update_in(cx, |s, window, cx| {
                s.insert_dropped_paths(&paths, window, cx);
            });
        })
        .detach();
    }

    fn composer_context_shelf(
        &self,
        colors: Palette,
        thread: &Thread,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let project = self.current_project();
        let project_name = project.path.as_ref().map(|_| project.name.clone());
        let branch = project
            .path
            .as_ref()
            .and_then(|root| self.git_snapshots.get(root))
            .and_then(|res| res.as_ref().ok())
            .map(|snap| snap.branch.clone());
        let started = !thread.blocks.is_empty() && !thread.unloaded;
        let usage_ratio = thread
            .usage
            .filter(|(_, size)| *size > 0)
            .map(|(used, size)| (used as f32 / size as f32).clamp(0.0, 1.0));
        let usage_pct = usage_ratio.map(|ratio| (ratio * 100.0).round() as u64);
        let draft_bytes = self.composer.read(cx).value().len();
        let large_draft_tokens = large_draft_est_tokens(draft_bytes);
        if branch.is_none()
            && project_name.is_none()
            && usage_pct.is_none()
            && !started
            && large_draft_tokens.is_none()
        {
            return None;
        }

        let usage_color = composer_usage_color(colors, usage_pct);

        let fresh_switch = thread.switch.as_ref().filter(|s| s.fresh_thread);
        let writing_note =
            fresh_switch.is_some_and(|s| matches!(s.note, crate::model::NoteStage::Writing(_)));
        let tip = match (thread.usage.filter(|(_, size)| *size > 0), usage_pct) {
            (Some((used, size)), Some(pct)) => format!(
                "Context · {} / {} ({pct}%) — Hand off to a fresh thread",
                super::dashboard::fmt_tokens(used),
                super::dashboard::fmt_tokens(size)
            ),
            _ => "Hand off to a fresh thread".to_string(),
        };
        let trigger = row()
            .id("context-handoff-button")
            .debug_selector(|| "context-handoff-button".into())
            .h(px(22.))
            .px(px(7.))
            .mx(px(-5.))
            .gap(px(5.))
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .active(|s| s.pt(px(1.)).opacity(0.85))
            .when_some(usage_pct, |s, pct| {
                let ratio = usage_ratio.unwrap_or(pct as f32 / 100.0);
                s.child(
                    row()
                        .gap(px(4.))
                        .items_center()
                        .text_color(rgb(usage_color))
                        .child(super::context_meter::ring(ratio, colors))
                        .child(div().font_family(mono()).child(format!("{pct}%"))),
                )
                .child(div().text_color(rgb(colors.quiet)).child("·"))
            })
            .map(|s| {
                if writing_note {
                    s.child(
                        row()
                            .gap(px(5.))
                            .items_center()
                            .text_color(rgb(colors.blue))
                            .child(spinner(colors))
                            .child("Writing note…"),
                    )
                } else if fresh_switch.is_some() {
                    s.child(
                        row()
                            .gap(px(4.))
                            .items_center()
                            .text_color(rgb(colors.blue))
                            .child(icon(IconName::ArrowRight).size(px(11.)))
                            .child("Handing off…"),
                    )
                } else {
                    s.child(
                        row()
                            .gap(px(4.))
                            .items_center()
                            .when(!started, |s| s.text_color(rgb(colors.quiet)))
                            .when(usage_pct.is_none(), |s| {
                                s.child(icon(IconName::ArrowRight).size(px(11.)))
                            })
                            .child("Hand off"),
                    )
                }
            })
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx));

        let right_slot = Some(
            self.popover_trigger(
                "context-handoff",
                trigger,
                Corner::BottomRight,
                290.,
                None,
                |s, weak, _| {
                    let thread = s.current_thread();
                    let empty = thread.is_none_or(|t| t.blocks.is_empty());
                    let loaded = thread.is_some_and(|t| !t.unloaded && !t.blocks.is_empty());
                    let busy = thread.is_some_and(|t| t.is_active());
                    let signed_out = thread.is_some_and(|t| {
                        s.agent_auth(t.agent) == crate::agent::AuthStatus::SignedOut
                    });
                    let pending_fresh = thread
                        .and_then(|t| t.switch.as_ref())
                        .filter(|p| p.fresh_thread)
                        .map(|p| {
                            (
                                p.note != crate::model::NoteStage::None,
                                matches!(p.note, crate::model::NoteStage::Writing(_)),
                            )
                        });
                    let any_switch = thread.is_some_and(|t| t.switch.is_some());
                    let usage_detail = thread
                        .and_then(|t| t.usage)
                        .filter(|(_, size)| *size > 0)
                        .map(|(used, size)| {
                            format!(
                                "{} / {}",
                                super::dashboard::fmt_tokens(used),
                                super::dashboard::fmt_tokens(size)
                            )
                        });

                    let mut entries = vec![Entry::Section(
                        icon(IconName::ArrowRight),
                        if busy {
                            "Hand off after this turn".into()
                        } else {
                            "Hand off to fresh thread".into()
                        },
                    )];

                    let waiting_instant = pending_fresh.is_some_and(|(note, _)| !note);
                    let mut instant_item = Item::new("Hand off")
                        .icon(IconName::ArrowRight)
                        .description("Start a fresh thread with a compact digest")
                        .checked(waiting_instant)
                        .disabled(!loaded)
                        .on_click({
                            let weak = weak.clone();
                            move |window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.request_fresh_handoff(false, window, cx);
                                });
                            }
                        });
                    if empty {
                        instant_item = instant_item.detail("No messages yet");
                    } else if waiting_instant {
                        instant_item = instant_item.detail("After this turn");
                    }
                    entries.push(Entry::Item(instant_item));

                    let waiting_note = pending_fresh.filter(|(note, _)| *note);
                    let mut note_item = Item::new("Hand off with a note")
                        .icon(icon(Glyph::Pencil))
                        .description("Have the current agent write a handoff note first")
                        .checked(waiting_note.is_some())
                        .disabled(!loaded || signed_out)
                        .on_click({
                            let weak = weak.clone();
                            move |window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.request_fresh_handoff(true, window, cx);
                                });
                            }
                        });
                    if empty {
                        note_item = note_item.detail("No messages yet");
                    } else if signed_out {
                        note_item = note_item.detail("Not signed in");
                    } else if let Some((_, writing)) = waiting_note {
                        note_item = note_item.detail(if writing {
                            "Writing note"
                        } else {
                            "After this turn"
                        });
                    }
                    entries.push(Entry::Item(note_item));

                    if any_switch {
                        let weak = weak.clone();
                        let label = if pending_fresh.is_some() {
                            "Cancel handoff"
                        } else {
                            "Cancel switch"
                        };
                        entries.push(Entry::Separator);
                        entries.push(Entry::Item(Item::new(label).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.cancel_agent_switch(cx));
                        })));
                    }

                    entries.push(Entry::Separator);
                    let mut inspect = Item::new("Inspect context")
                        .icon(icon(Glyph::Gauge))
                        .on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.show_side(Side::Budget, cx));
                        });
                    if let Some(detail) = usage_detail {
                        inspect = inspect.detail(detail);
                    }
                    entries.push(Entry::Item(inspect));
                    entries
                },
                cx,
            ),
        );

        Some(
            row()
                .w_full()
                .max_w(px(COLUMN))
                .mx_auto()
                .px(px(14.))
                .child(
                    row()
                        .w_full()
                        .h(px(28.))
                        .px(px(12.))
                        .gap(px(10.))
                        .items_center()
                        .rounded_t(px(colors.corner(11.)))
                        .bg(rgb(colors.chrome))
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(rgb(colors.row_border))
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .text_color(rgb(colors.muted))
                        .when_some(branch, |s, branch| {
                            s.child(
                                row()
                                    .gap(px(5.))
                                    .items_center()
                                    .min_w_0()
                                    .child(icon(Glyph::Branch).size(px(12.)).text_color(rgb(colors.quiet)))
                                    .child(div().font_family(mono()).truncate().max_w(px(180.)).child(branch)),
                            )
                        })
                        .when_some(project_name, |s, name| {
                            s.child(
                                row()
                                    .gap(px(5.))
                                    .items_center()
                                    .min_w_0()
                                    .child(icon(IconName::Folder).size(px(12.)).text_color(rgb(colors.quiet)))
                                    .child(div().truncate().max_w(px(200.)).child(name)),
                            )
                        })
                        .child(div().flex_1())
                        .when_some(large_draft_tokens, |s, tokens| {
                            let formatted = super::side::compact_tokens_label(tokens);
                            s.child(
                                row()
                                    .id("composer-large-draft")
                                    .debug_selector(|| "composer-large-draft".into())
                                    .h(px(20.))
                                    .px(px(6.))
                                    .gap(px(4.))
                                    .items_center()
                                    .flex_shrink_0()
                                    .rounded(px(5.))
                                    .bg(rgb(colors.amber_tint))
                                    .border_1()
                                    .border_color(Hsla::from(rgb(colors.amber)).opacity(0.24))
                                    .font_family(mono())
                                    .text_size(px(crate::theme::scaled_mono(10.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.amber))
                                    .tooltip(|w, cx| {
                                        Tooltip::new(
                                            "Large pasted text or logs add to prompt tokens for this turn and stay in thread history",
                                        )
                                        .build(w, cx)
                                    })
                                    .child(format!("~{formatted} draft tok")),
                            )
                        })
                        .when_some(right_slot, |s, slot| s.child(slot)),
                ),
        )
    }

    /// Messages waiting for the turn to end, in a tray on top of the composer.
    /// Each can be steered in now, edited in place, deleted, or moved, by drag
    /// or from its menu.
    fn queue_tray(&self, colors: Palette, thread: &Thread, top: bool, cx: &mut Context<Self>) -> Option<Div> {
        if thread.queued.is_empty() {
            return None;
        }
        let count = thread.queued.len();
        let can_steer = thread.can_steer_now();
        let can_interrupt = thread.can_interrupt_now();
        let editing = self.queue_edit.as_ref().filter(|(t, ..)| *t == thread.id);
        let small = px(crate::theme::scaled_ui(12.));
        let button = |id: SharedString| {
            let selector = id.to_string();
            row()
                .id(id)
                .debug_selector(move || selector.clone())
                .h(px(24.))
                .px(px(6.))
                .gap(px(5.))
                .flex_shrink_0()
                .rounded(px(6.))
                .text_size(small)
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
        };
        let rows = thread.queued.iter().enumerate().map(|(i, message)| {
            let id = message.id;
            let editor = editing.filter(|(_, e, _)| *e == id).map(|(_, _, editor)| editor.clone());
            let base = row()
                .id(ElementId::from(SharedString::from(format!("queued-{id}"))))
                .w_full()
                .min_h(px(40.))
                .px(px(12.))
                .gap(px(10.))
                .when(i > 0, |s| s.border_t_1().border_color(rgb(colors.row_border)));
            if let Some(editor) = editor {
                return base
                    .py(px(6.))
                    .items_start()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_mouse_down_out(cx.listener(|s, _, window, cx| {
                        s.close_queued_edit(false, false, window, cx);
                    }))
                    .child(
                        div()
                            .key_context("QueueEdit")
                            .flex_1()
                            .min_w_0()
                            .pt(px(4.))
                            .text_size(px(crate::theme::scaled_ui(13.)))
                            .child(Input::new(&editor).appearance(false).p_0()),
                    )
                    .child(
                        button(format!("queued-cancel-{id}").into())
                            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                            .child("Cancel")
                            .tooltip(|w, cx| Tooltip::new("Keep it as it was · esc").build(w, cx))
                            .on_click(cx.listener(|s, _, window, cx| s.finish_queued_edit(false, window, cx))),
                    )
                    .child(
                        button(format!("queued-save-{id}").into())
                            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                            .text_color(rgb(colors.text))
                            .child("Save")
                            .tooltip(|w, cx| Tooltip::new("Save · ↵\nNew line · ⇧↵").build(w, cx))
                            .on_click(cx.listener(|s, _, window, cx| s.finish_queued_edit(true, window, cx))),
                    );
            }
            let text = message.shown.to_string();
            let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim().to_string();
            let dragged = DraggedQueued { id, text: first_line.clone() };
            base.items_center()
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedQueued>(move |s, _, _, _| s.bg(rgb(colors.hover)))
                .on_drop(cx.listener(move |s, dragged: &DraggedQueued, _, cx| s.drop_queued(dragged.id, id, cx)))
                .child(
                    div()
                        .id(ElementId::from(SharedString::from(format!("queued-grip-{id}"))))
                        .flex_shrink_0()
                        .cursor_grab()
                        .text_color(rgb(colors.quiet))
                        .child(icon(IconName::Menu).size(px(13.)))
                        .tooltip(|w, cx| Tooltip::new("Drag to reorder").build(w, cx)),
                )
                .child(
                    div()
                        .id(ElementId::from(SharedString::from(format!("queued-text-{id}"))))
                        .debug_selector(move || format!("queued-text-{id}"))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(crate::theme::scaled_ui(13.)))
                        .text_color(rgb(colors.text))
                        .cursor_text()
                        .child(first_line)
                        .tooltip(move |w, cx| Tooltip::new(text.clone()).build(w, cx))
                        .on_click(cx.listener(move |s, _, window, cx| s.edit_queued(id, window, cx))),
                )
                .when(can_steer, |s| {
                    s.child(
                        button(format!("queued-steer-{id}").into())
                            .child(icon(IconName::Redo).size(px(12.)))
                            .child("Steer")
                            .tooltip(|w, cx| Tooltip::new("Send into the running turn now").build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| s.steer_queued(id, cx))),
                    )
                })
                .when(!can_steer && can_interrupt, |s| {
                    s.child(
                        button(format!("queued-interrupt-{id}").into())
                            .child(icon(IconName::Redo).size(px(12.)))
                            .child("Interrupt & send")
                            .tooltip(|w, cx| Tooltip::new("Cancel the running turn and send now").build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| s.interrupt_queued(id, cx))),
                    )
                })
                .child(
                    button(format!("queued-delete-{id}").into())
                        .child(icon(IconName::Delete).size(px(13.)))
                        .tooltip(|w, cx| Tooltip::new("Delete").build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| s.remove_queued(id, cx))),
                )
                .child(
                    button(format!("queued-more-{id}").into())
                        .child(icon(IconName::Ellipsis).size(px(13.)))
                        .on_click(cx.listener(move |s, e: &ClickEvent, window, cx| {
                            s.queued_menu(id, i, count, e.position(), window, cx)
                        })),
                )
        });
        Some(
            row().w_full().max_w(px(COLUMN)).mx_auto().px(px(14.)).child(
                col()
                    .id("queue-tray")
                    .debug_selector(|| "queue-tray".into())
                    .w_full()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .when(top, |s| s.rounded_t(px(colors.corner(12.))).border_t_1())
                    .border_l_1()
                    .border_r_1()
                    .border_color(rgb(colors.row_border))
                    .bg(rgb(colors.chrome))
                    .children(rows),
            ),
        )
    }

    /// The menu behind a queued message's ⋯ button.
    fn queued_menu(
        &mut self,
        id: u64,
        index: usize,
        count: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let (can_steer, can_interrupt) = weak
                .upgrade()
                .and_then(|w| {
                    let t = w.read(cx).current_thread()?;
                    Some((t.can_steer_now(), t.can_interrupt_now()))
                })
                .unwrap_or((false, false));
            let item = |label: &'static str, enabled: bool, act: fn(&mut Workspace, u64, &mut Window, &mut Context<Workspace>)| {
                let weak = weak.clone();
                Entry::Item(Item::new(label).disabled(!enabled).on_click(move |window, cx| {
                    let _ = weak.update(cx, |s, cx| act(s, id, window, cx));
                }))
            };
            let mut entries = vec![
                item("Edit", true, |s, id, window, cx| s.edit_queued(id, window, cx)),
            ];
            if can_steer {
                entries.push(item("Steer now", true, |s, id, _, cx| s.steer_queued(id, cx)));
            } else if can_interrupt {
                entries.push(item("Interrupt and send now", true, |s, id, _, cx| s.interrupt_queued(id, cx)));
            }
            entries.extend([
                Entry::Separator,
                item("Send next", index > 0, |s, id, _, cx| s.shift_queued(id, None, cx)),
                item("Move up", index > 0, |s, id, _, cx| s.shift_queued(id, Some(-1), cx)),
                item("Move down", index + 1 < count, |s, id, _, cx| s.shift_queued(id, Some(1), cx)),
                Entry::Separator,
                item("Delete", true, |s, id, _, cx| s.remove_queued(id, cx)),
            ]);
            entries
        });
        self.open_popover(true, "queued-menu", position, Corner::BottomRight, 210., None, build, window, cx);
    }

    fn has_pending_handoff(&self) -> bool {
        self.pending_handoff_seed
            .as_ref()
            .zip(self.current_thread())
            .is_some_and(|((target_id, digest), thread)| {
                thread.id == *target_id && !digest.trim().is_empty()
            })
    }

    fn composer_handoff_strip(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (target_id, digest) = self.pending_handoff_seed.as_ref()?;
        if !self.current_thread().is_some_and(|t| t.id == *target_id) || digest.trim().is_empty() {
            return None;
        }
        let is_note = digest.contains("\n## Note from ");
        let preview = digest
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(4)
            .collect::<Vec<_>>()
            .join("\n");
        let heading = if is_note {
            "Previous thread handoff note"
        } else {
            "Previous thread summary"
        };
        let tip = if preview.is_empty() {
            format!("{heading} will be sent with your next message")
        } else {
            format!("{heading} attached:\n{preview}")
        };
        Some(
            row()
                .px(px(14.))
                .pt(px(12.))
                .child(
                    row()
                        .id("composer-handoff-badge")
                        .debug_selector(|| "composer-handoff-badge".into())
                        .px(px(10.))
                        .py(px(5.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(colors.corner(8.)))
                        .bg(rgb(colors.chrome))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .text_color(rgb(colors.muted))
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .child(if is_note {
                            icon(Glyph::Pencil).size(px(11.))
                        } else {
                            icon(IconName::ArrowRight).size(px(11.))
                        })
                        .child(if is_note {
                            "Handoff note attached"
                        } else {
                            "Handoff context attached"
                        })
                        .child(
                            row()
                                .id("remove-composer-handoff")
                                .debug_selector(|| "remove-composer-handoff".into())
                                .ml(px(2.))
                                .size(px(16.))
                                .justify_center()
                                .rounded_full()
                                .text_color(rgb(colors.muted))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.panel)).text_color(rgb(colors.text)))
                                .child(icon(IconName::Close).size(px(10.)))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.pending_handoff_seed = None;
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    fn composer_image_strip(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        if self.composer_images.is_empty() {
            return None;
        }
        Some(
            row()
                .px(px(14.))
                .pt(px(12.))
                .gap(px(8.))
                .flex_wrap()
                .children(self.composer_images.iter().enumerate().map(|(idx, item)| {
                    let badge = format!("Image {}", idx + 1);
                    let preview_label = SharedString::from(format!("{badge} · {}", item.label));
                    let tip = format!("{badge} · {} · Click to view", item.label);
                    let open_path = item.path.clone();
                    div()
                        .id(("composer-image", idx))
                        .debug_selector(move || format!("composer-image-{idx}"))
                        .relative()
                        .size(px(56.))
                        .flex_shrink_0()
                        .rounded(px(10.))
                        .overflow_hidden()
                        .bg(rgb(colors.chrome))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(colors.text)).shadow_sm())
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.preview_image = Some((open_path.clone(), preview_label.clone()));
                            cx.notify();
                        }))
                        .child(img(item.path.clone()).size_full().object_fit(ObjectFit::Cover))
                        .child(
                            div()
                                .absolute()
                                .left(px(4.))
                                .bottom(px(4.))
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(Hsla::from(rgb(colors.background)).opacity(0.86))
                                .text_size(px(10.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text))
                                .child(badge),
                        )
                        .child(
                            row()
                                .id(("remove-composer-image", idx))
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(18.))
                                .justify_center()
                                .rounded_full()
                                .bg(Hsla::from(rgb(colors.background)).opacity(0.86))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .text_color(rgb(colors.muted))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.panel)).text_color(rgb(colors.text)))
                                .child(icon(IconName::Close).size(px(10.)))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    if idx < s.composer_images.len() {
                                        s.composer_images.remove(idx);
                                        cx.notify();
                                    }
                                })),
                        )
                })),
        )
    }

    pub(super) fn composer_view(&self, colors: Palette, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> Div {
        let draft = self.composer.read(cx).value();
        let empty = draft.trim().is_empty() && self.composer_images.is_empty();
        let shell_mode = super::composer_keys::is_shell_input(&draft);
        let shell_ready = super::composer_keys::extract_shell_command(&draft).is_some();
        let work_mode = thread.work_mode;
        let busy = thread.state.busy();
        let busy_queue = busy && !shell_mode;
        let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        // The composer sits low in the window, so its menus open upward.
        let agent_name = self.agent_name(thread);
        let agent_label = match &thread.switch {
            Some(switch) if switch.fresh_thread => format!("{agent_name} → Fresh thread"),
            Some(switch) => format!("{agent_name} → {}", switch.to),
            None => agent_name.to_string(),
        };
        let has_model = thread.settings.iter().any(|s| s.role == Role::Model);
        let agent = self.popover_trigger(
            "agent",
            row()
                .id("agent-button")
                .h(px(24.))
                .px(px(7.))
                .gap(px(5.))
                .rounded_full()
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                .active(|s| s.pt(px(1.)).opacity(0.85))
                .child(icon(self.agent_glyph(thread.agent)).size(px(13.)))
                .when(!has_model || thread.switch.is_some(), |s| {
                    s.child(div().max_w(px(120.)).truncate().child(agent_label.clone()))
                })
                .tooltip(move |w, cx| {
                    Tooltip::new(format!("Agent · {agent_label}")).build(w, cx)
                }),
            Corner::BottomRight,
            260.,
            None,
            |s, weak, _| {
                let thread = s.current_thread();
                let started = thread.is_some_and(|t| !t.blocks.is_empty());
                let current = thread.map(|t| t.agent);
                let loaded = thread.is_some_and(|t| !t.unloaded);
                let busy = thread.is_some_and(|t| !t.can_hand_off());
                let pending_agent = thread
                    .and_then(|t| t.switch.as_ref())
                    .filter(|p| !p.fresh_thread)
                    .map(|p| {
                        (
                            p.agent,
                            p.note != crate::model::NoteStage::None,
                            matches!(p.note, crate::model::NoteStage::Writing(_)),
                        )
                    });
                let pending_fresh = thread
                    .and_then(|t| t.switch.as_ref())
                    .filter(|p| p.fresh_thread)
                    .map(|p| {
                        (
                            p.note != crate::model::NoteStage::None,
                            matches!(p.note, crate::model::NoteStage::Writing(_)),
                        )
                    });
                let mut entries = vec![match (started, busy) {
                    (false, _) => Entry::Section(icon(Glyph::Message), "Agent".into()),
                    (true, false) => Entry::Section(icon(IconName::ArrowRight), "Hand off to".into()),
                    (true, true) => Entry::Section(icon(IconName::ArrowRight), "Switch after this turn".into()),
                }];
                let agent_items = |entries: &mut Vec<Entry>, note: bool| {
                    for (i, spec) in s.settings.agents.iter().enumerate() {
                        let weak = weak.clone();
                        let signed_out = s.agent_auth(i) == crate::agent::AuthStatus::SignedOut;
                        let is_current = current == Some(i);
                        if started && is_current {
                            let waiting = pending_fresh.filter(|(n, _)| *n == note);
                            let mut item = Item::new(spec.name.clone())
                                .icon(super::chrome::agent_glyph(Some(spec)))
                                .checked(waiting.is_some())
                                .disabled(!loaded || (note && signed_out))
                                .on_click(move |window, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.request_fresh_handoff(note, window, cx);
                                    });
                                });
                            if note && signed_out {
                                item = item.detail("Not signed in");
                            } else if let Some((_, writing)) = waiting {
                                item = item.detail(if writing { "Writing note" } else { "After this turn" });
                            } else {
                                item = item.detail("Fresh thread");
                            }
                            entries.push(Entry::Item(item));
                            continue;
                        }
                        let waiting = pending_agent.filter(|(a, n, _)| *a == i && *n == note);
                        let mut item = Item::new(spec.name.clone())
                            .icon(super::chrome::agent_glyph(Some(spec)))
                            .checked(if started { waiting.is_some() } else { is_current })
                            .disabled(signed_out || (started && !loaded))
                            .on_click(move |window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    if note {
                                        s.request_agent_switch_with(i, true, cx)
                                    } else {
                                        s.request_agent_switch(i, window, cx)
                                    }
                                });
                            });
                        if signed_out {
                            item = item.detail("Not signed in");
                        } else if let Some((_, _, writing)) = waiting {
                            item = item.detail(if writing { "Writing note" } else { "After this turn" });
                        }
                        entries.push(Entry::Item(item));
                    }
                };
                agent_items(&mut entries, false);
                if started {
                    entries.push(Entry::Separator);
                    entries.push(Entry::Section(icon(Glyph::Pencil), "Hand off with a note".into()));
                    agent_items(&mut entries, true);
                }
                if pending_agent.is_some() || pending_fresh.is_some() {
                    let weak = weak.clone();
                    let label = if pending_fresh.is_some() {
                        "Cancel handoff"
                    } else {
                        "Cancel switch"
                    };
                    entries.push(Entry::Separator);
                    entries.push(Entry::Item(Item::new(label).on_click(move |_, cx| {
                        let _ = weak.update(cx, |s, cx| s.cancel_agent_switch(cx));
                    })));
                }
                entries
            },
            cx,
        );
        let mode = thread.settings.iter().find(|s| s.role == Role::Mode).map(|setting| {
            self.popover_trigger(
                "mode",
                option(
                    colors,
                    "mode-button",
                    Glyph::ShieldCheck,
                    setting.current_name().to_string(),
                    "How much the agent may do before asking",
                ),
                Corner::BottomLeft,
                300.,
                None,
                move |s, weak, _| {
                    s.setting(Role::Mode)
                        .map(|setting| choices(setting, weak, true))
                        .unwrap_or_default()
                },
                cx,
            )
        });
        let model = thread.settings.iter().find(|s| s.role == Role::Model).map(|setting| {
            let full_name = setting.current_name().to_string();
            let short = short_model_name(&full_name);
            self.popover_trigger(
                "model",
                row()
                    .id("model-button")
                    .h(px(24.))
                    .max_w(px(168.))
                    .px(px(7.))
                    .rounded_full()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.text))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .active(|s| s.pt(px(1.)).opacity(0.85))
                    .child(div().truncate().child(short))
                    .tooltip(move |w, cx| {
                        Tooltip::new(format!("Model · {full_name}")).build(w, cx)
                    }),
                Corner::BottomRight,
                300.,
                (setting.choices.len() > 5).then_some("Filter models…"),
                move |s, weak, _| {
                    s.setting(Role::Model)
                        .map(|setting| choices(setting, weak, false))
                        .unwrap_or_default()
                },
                cx,
            )
        });
        // Effort is a scale, so it gets a tactile track popover rather than a list.
        let effort = thread.settings.iter().find(|s| s.role == Role::Effort).map(|setting| {
            self.anchor(
                "effort",
                row()
                    .id("effort-button")
                    .h(px(22.))
                    .px(px(7.))
                    .gap(px(4.))
                    .rounded_full()
                    .bg(rgb(if self.effort_open { colors.hover } else { colors.panel }))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(if self.effort_open { colors.text } else { colors.muted }))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .active(|s| s.pt(px(1.)).opacity(0.85))
                    .child(icon(Glyph::Gauge).size(px(11.)))
                    .child(div().truncate().child(setting.current_name().to_string()))
                    .tooltip(|w, cx| Tooltip::new("Reasoning effort").build(w, cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, window, cx| {
                            window.prevent_default();
                            if s.effort_open {
                                s.dismissed = Some(("effort", Instant::now()));
                                s.close_effort(cx);
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                        s.toggle_effort(!e.is_keyboard(), cx);
                    })),
            )
        });
        let attach = row()
            .id("attach-files")
            .size(px(28.))
            .flex_shrink_0()
            .justify_center()
            .rounded_full()
            .bg(rgb(colors.hover))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.selected)).text_color(rgb(colors.text)))
            .active(|s| s.pt(px(1.)).opacity(0.85))
            .child(icon(IconName::Plus).size(px(13.)))
            .tooltip(|w, cx| Tooltip::new("Attach files or folders").build(w, cx))
            .on_click(cx.listener(|s, _, window, cx| s.pick_attachments(window, cx)));
        let stop = busy.then(|| {
            row()
                .id("stop")
                .size(px(28.))
                .ml_1()
                .flex_shrink_0()
                .justify_center()
                .rounded_full()
                .bg(rgb(colors.hover))
                .border_1()
                .border_color(rgb(colors.border))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| {
                    s.bg(rgb(colors.red_tint))
                        .border_color(rgb(colors.red))
                        .text_color(rgb(colors.red))
                })
                .active(|s| s.pt(px(1.)).opacity(0.85))
                .child(icon(Glyph::Stop).size(px(11.)))
                .tooltip(|w, cx| Tooltip::new("Stop · esc").build(w, cx))
                .on_click(cx.listener(|s, _, _, cx| s.stop(cx)))
        });
        // An interrupted thread with nothing typed offers to carry on instead.
        let resume = !shell_mode && empty && thread.interrupted();
        let interrupt_mode = thread.ready && !thread.supports_steering;
        let face = super::send_morph::Face::pick(busy, shell_mode, shell_ready, empty, resume);
        let target = super::send_morph::expanded_width(face.action.label(), window);
        let frame = self.send_morph.borrow_mut().frame(face, target, !crate::motion::reduced());
        if frame.moving {
            window.request_animation_frame();
        }
        // The stop folds into the morph when nothing is typed, and slides back out beside Queue.
        let reveal = if shell_mode { 1. } else { frame.open };
        let stop = stop.filter(|_| reveal > 0.01).map(|b| div().flex_shrink_0().w(px(32. * reveal)).overflow_hidden().opacity(reveal).child(b));
        let stop_face = face.action == super::send_morph::Action::Stop;
        let primary_send = super::send_morph::button("send", face, &frame, colors)
            .tooltip(move |w, cx| {
                if stop_face {
                    return Tooltip::new("Stop · esc").build(w, cx);
                }
                if shell_mode {
                    return Tooltip::new("Run command").build(w, cx);
                }
                let tip = if resume {
                    "Continue · ↵"
                } else if !busy {
                    "Send · ↵ or ⌘↵"
                } else if interrupt_mode {
                    "Queue after this turn · ↵\nInterrupt and send now · ⌘↵"
                } else {
                    "Queue after this turn · ↵\nSteer now · ⌘↵"
                };
                Tooltip::new(format!(
                    "{tip}\nStart or continue list · ⇧↵\nPlain newline · ⌥↵\nNumber lines · ⌘⇧7 · Move point · ⌥⇧↑↓"
                ))
                .build(w, cx)
            })
            .on_click(cx.listener(move |s, _, w, cx| if stop_face { s.stop(cx) } else { s.submit(&Submit, w, cx) }));
        let send = if busy_queue {
            let thread_id = thread.id;
            let menu = self.popover_trigger(
                "send-actions",
                row()
                    .id("send-actions")
                    .debug_selector(|| "send-actions".into())
                    .h(px(26.))
                    .w(px(18.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded(px(colors.corner(7.)))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .text_color(rgb(if empty { colors.quiet } else { colors.muted }))
                    .when(!empty, |s| {
                        s.cursor_pointer()
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .active(|s| s.pt(px(1.)).bg(rgb(colors.selected)))
                    })
                    .child(icon(IconName::ChevronDown).size(px(11.))),
                Corner::BottomRight,
                250.,
                None,
                move |s, weak, cx| {
                    let draft_empty = s.composer.read(cx).value().trim().is_empty() && s.composer_images.is_empty();
                    let active_thread = s.current_thread().filter(|t| t.id == thread_id);
                    let is_busy = active_thread.is_some_and(|t| t.state.busy());
                    let interrupt = active_thread.is_some_and(Thread::can_interrupt_now);
                    let immediate_label = if interrupt {
                        "Interrupt and send now"
                    } else {
                        "Steer now"
                    };
                    let immediate_detail = if draft_empty {
                        "Write a message first"
                    } else if !is_busy {
                        "Available while working"
                    } else {
                        "⌘↵"
                    };
                    let queue = weak.clone();
                    let steer = weak.clone();
                    vec![
                        Entry::Item(
                            Item::new("Queue after this turn")
                                .detail("↵")
                                .disabled(draft_empty)
                                .on_click(move |window, cx| {
                                    let _ = queue.update(cx, |s, cx| {
                                        if s.current_thread().is_some_and(|t| t.id == thread_id) {
                                            s.submit_composer(false, window, cx);
                                        }
                                    });
                                }),
                        ),
                        Entry::Item(
                            Item::new(immediate_label)
                                .detail(immediate_detail)
                                .disabled(draft_empty || !is_busy)
                                .on_click(move |window, cx| {
                                    let _ = steer.update(cx, |s, cx| {
                                        if s.current_thread().is_some_and(|t| t.id == thread_id) {
                                            s.submit_composer(true, window, cx);
                                        }
                                    });
                                }),
                        ),
                    ]
                },
                cx,
            );
            row()
                .id("send-split")
                .ml_1()
                .gap(px(2.))
                .flex_shrink_0()
                .child(primary_send)
                .child(menu)
                .into_any_element()
        } else {
            primary_send.ml_1().into_any_element()
        };
        let has_effort = effort.is_some();
        let mut model_group = row()
            .h(px(28.))
            .px(px(3.))
            .gap(px(2.))
            .items_center()
            .rounded(px(colors.corner(14.)))
            .bg(rgb(colors.chrome))
            .border_1()
            .border_color(rgb(colors.row_border))
            .child(agent);
        if let Some(model_el) = model {
            model_group = model_group
                .child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("·"))
                .child(model_el);
        }
        if let Some(effort_el) = effort {
            if has_effort && !has_model {
                model_group = model_group.child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("·"));
            } else if has_effort {
                model_group = model_group.child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("·"));
            }
            model_group = model_group.child(effort_el);
        }
        let work_mode_badge = {
            let is_plan = work_mode == crate::model::WorkMode::Plan;
            let (fg, bg) = if is_plan {
                (colors.amber, colors.amber_tint)
            } else {
                (colors.blue, colors.blue_tint)
            };
            let label_text = if is_plan { "Plan" } else { "Build" };
            let tip = if is_plan {
                "Plan mode (read-only) · Press Tab to switch to Build"
            } else {
                "Build mode · Press Tab to switch to Plan"
            };
            row()
                .id("composer-work-mode-badge")
                .debug_selector(|| "composer-work-mode-badge".into())
                .h(px(22.))
                .px(px(7.))
                .gap(px(4.))
                .items_center()
                .flex_shrink_0()
                .rounded(px(colors.corner(6.)))
                .bg(rgb(bg))
                .border_1()
                .border_color(Hsla::from(rgb(fg)).opacity(0.4))
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.)))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(fg))
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                .on_click(cx.listener(|s, _, _, cx| s.toggle_work_mode(cx)))
                .child(label_text)
        };
        let shell_badge = shell_mode.then(|| {
            row()
                .id("composer-shell-badge")
                .debug_selector(|| "composer-shell-badge".into())
                .h(px(22.))
                .px(px(7.))
                .gap(px(4.))
                .items_center()
                .flex_shrink_0()
                .rounded(px(colors.corner(6.)))
                .bg(rgb(colors.green_tint))
                .border_1()
                .border_color(Hsla::from(rgb(colors.green)).opacity(0.4))
                .font_family(mono())
                .text_size(px(crate::theme::scaled_mono(11.)))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.green))
                .tooltip(|w, cx| {
                    Tooltip::new("Inline shell mode · Runs command locally and attaches output")
                        .build(w, cx)
                })
                .child("! Shell")
        });
        // Composer card centered beneath the transcript.
        let composer_anchors = self.anchors.clone();
        let composer = col()
            .debug_selector(|| "composer-card".into())
            .relative()
            .w_full()
            .max_w(px(COLUMN))
            .mx_auto()
            .min_h(px(90.))
            .rounded(px(colors.corner(16.)))
            .border_1()
            .border_color(if focused {
                Hsla::from(rgb(colors.text)).opacity(0.24)
            } else {
                rgb(colors.border).into()
            })
            // Frosted over the transcript when glass is on.
            .map(|s| colors.frosted(s, colors.card_bg(), px(colors.corner(16.))))
            .overflow_hidden()
            .when(!colors.is_opencode(), |s| s.shadow_md())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, window, cx| {
                    window.prevent_default();
                    if s.popup.is_none() && !s.composer.read(cx).focus_handle(cx).is_focused(window) {
                        s.composer.update(cx, |input, cx| input.focus(window, cx));
                    }
                }),
            )
            .group_drag_over::<ExternalPaths>(CHAT_DROP, move |s| {
                s.bg(rgb(colors.blue_tint)).border_color(rgb(colors.blue))
            })
            // Ahead of the input's own paste, which only knows text.
            .capture_action(cx.listener(|s, _: &gpui_component::input::Paste, window, cx| {
                if s.paste_image(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .children(self.composer_handoff_strip(colors, cx))
            .children(self.composer_image_strip(colors, cx))
            .child(
                div()
                    .key_context("Composer")
                    .capture_action(cx.listener(|s, _: &gpui_component::input::MoveUp, window, cx| {
                        if s.handle_composer_move_up(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|s, _: &gpui_component::input::MoveDown, window, cx| {
                        if s.handle_composer_move_down(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|s, _: &gpui_component::input::IndentInline, window, cx| {
                        super::composer_keys::handle_composer_tab(
                            s,
                            window,
                            cx,
                            Workspace::toggle_work_mode,
                        );
                    }))
                    .flex_1()
                    .cursor_text()
                    .px(px(16.))
                    .pt(px(if self.composer_images.is_empty() && !self.has_pending_handoff() {
                        14.
                    } else {
                        8.
                    }))
                    .pb(px(6.))
                    .child(
                    // No padding of its own, so its text starts at its top-left and chips land true.
                    div().relative().child(Input::new(&self.composer).appearance(false).p_0()).child(self.chip_overlay(colors)),
                ),
            )
            .child(
                row()
                    .h(px(42.))
                    .px(px(14.))
                    .pb(px(8.))
                    .gap(px(10.))
                    .items_center()
                    // Cluster 1: Attach + WorkMode/Shell + Mode + Allow all
                    .child(
                        row()
                            .gap(px(5.))
                            .items_center()
                            .child(attach)
                            .child(work_mode_badge)
                            .children(shell_badge)
                            .children(mode)
                            .when(thread.allow_all_permissions, |s| {
                                s.child(
                                    row()
                                        .id("composer-allow-all")
                                        .debug_selector(|| "composer-allow-all".into())
                                        .h(px(24.))
                                        .px(px(8.))
                                        .gap(px(4.))
                                        .rounded_full()
                                        .bg(rgb(colors.green_tint))
                                        .border_1()
                                        .border_color(Hsla::from(rgb(colors.green)).opacity(0.45))
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.green))
                                        .cursor_pointer()
                                        .hover(|s| s.opacity(0.85))
                                        .tooltip(|w, cx| {
                                            Tooltip::new("Auto-approving all permissions in this thread · Click to turn off")
                                                .build(w, cx)
                                        })
                                        .child(icon(Glyph::ShieldCheck).size(px(11.)))
                                        .child("Allow all")
                                        .child(icon(IconName::Close).size(px(10.)))
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.disable_allow_all_for_thread(cx);
                                        })),
                                )
                            })
                            .when(thread.session.is_some() && !thread.ready, |s| {
                                s.child(
                                    row()
                                        .px(px(6.))
                                        .gap(px(5.))
                                        .text_size(px(crate::theme::scaled_ui(11.5)))
                                        .text_color(rgb(colors.quiet))
                                        .child(spinner(colors))
                                        .child("Connecting…"),
                                )
                            }),
                    )
                    // Cluster 2: Unified Agent · Model · Effort pill
                    .child(model_group)
                    .child(div().flex_1())
                    // Cluster 3: Stop + Queue / Steer split button
                    .child(
                        row()
                            .gap(px(4.))
                            .items_center()
                            .children(stop)
                            .child(send),
                    ),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        composer_anchors.borrow_mut().insert("composer-box", bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        let composer = self.with_command_menu(composer, colors, window, cx);
        let composer = self.with_mention_menu(composer, colors, window, cx);
        let shelf = self.composer_context_shelf(colors, thread, cx);
        let queue = self.queue_tray(colors, thread, shelf.is_none(), cx);
        let import_hint = thread.import_hint.then(|| {
            row()
                .w_full()
                .max_w(px(COLUMN))
                .mx_auto()
                .px(px(14.))
                .pb(px(6.))
                .gap(px(6.))
                .items_center()
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(colors.quiet))
                .child(icon(IconName::Info).size(px(12.)))
                .child("If this session is still open in Claude Code, exit it there first.")
        });
        let shell = col()
            .w_full()
            .children(import_hint)
            .children(shelf)
            .children(queue)
            .child(self.composer_motion.wrap(composer));
        div().w_full().px_5().pb_4().pt_2().child(shell)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn downscales_oversized_png_attachments_only() {
        let encode_png = |w: u32, h: u32| -> Vec<u8> {
            let img = image::DynamicImage::new_rgba8(w, h);
            let mut buf = std::io::Cursor::new(Vec::new());
            img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
            buf.into_inner()
        };

        let large = encode_png(2560, 1440);
        let (resized, ext) = super::downscale_image_bytes(&large, 1280).expect("2560x1440 should downscale");
        assert_eq!(ext, "png");
        let decoded = image::load_from_memory(&resized).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1280, 720));

        let portrait = encode_png(1440, 2560);
        let (resized_portrait, ext_portrait) =
            super::downscale_image_bytes(&portrait, 1280).expect("1440x2560 should downscale");
        assert_eq!(ext_portrait, "png");
        let decoded_portrait = image::load_from_memory(&resized_portrait).unwrap();
        assert_eq!((decoded_portrait.width(), decoded_portrait.height()), (720, 1280));

        let small = encode_png(640, 480);
        assert_eq!(super::downscale_image_bytes(&small, 1280), None);
        assert_eq!(super::downscale_image_bytes(&encode_png(1280, 1280), 1280), None);
        assert_eq!(super::downscale_image_bytes(b"not an image", 1280), None);
    }

    #[test]
    fn downscales_opaque_image_to_smaller_jpeg_and_preserves_transparent_png() {
        let noisy_rgba = |w: u32, h: u32, alpha: u8| -> Vec<u8> {
            let mut img = image::RgbaImage::new(w, h);
            for (x, y, pixel) in img.enumerate_pixels_mut() {
                let r = ((x.wrapping_mul(37) ^ y.wrapping_mul(17)) & 0xff) as u8;
                let g = ((x.wrapping_mul(53).wrapping_add(y.wrapping_mul(29))) & 0xff) as u8;
                let b = ((x ^ y).wrapping_mul(97) & 0xff) as u8;
                *pixel = image::Rgba([r, g, b, alpha]);
            }
            let mut buf = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut buf, image::ImageFormat::Png)
                .unwrap();
            buf.into_inner()
        };

        // Opaque RGBA image (all alpha == 255) should encode as a smaller JPEG.
        let opaque_png = noisy_rgba(1600, 1200, 255);
        let (optimized, ext) = super::downscale_image_bytes(&opaque_png, 1280).expect("opaque image should downscale");
        assert_eq!(ext, "jpg");
        assert!(optimized.len() < opaque_png.len());
        let decoded = image::load_from_memory(&optimized).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1280, 960));

        // Semi-transparent RGBA image must preserve PNG.
        let transparent_png = noisy_rgba(1600, 1200, 128);
        let (kept_png, ext) =
            super::downscale_image_bytes(&transparent_png, 1280).expect("transparent image should downscale");
        assert_eq!(ext, "png");
        let decoded = image::load_from_memory(&kept_png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1280, 960));
    }

    #[test]
    fn short_model_name_trims_default_and_long_vendor_prefix() {
        assert_eq!(super::short_model_name("GPT-5.4 (default)"), "GPT-5.4");
        assert_eq!(super::short_model_name("Claude Sonnet 4"), "Claude Sonnet 4");
        assert_eq!(
            super::short_model_name("Claude Sonnet 4.5 Thinking"),
            "Sonnet 4.5 Thinking"
        );
    }

    #[test]
    fn composer_thresholds_and_large_draft_detection() {
        let colors = crate::theme::Palette::dark(crate::settings::ThemePreset::Ink);
        assert_eq!(super::composer_usage_color(colors, Some(74)), colors.muted);
        assert_eq!(super::composer_usage_color(colors, Some(75)), colors.amber);
        assert_eq!(super::composer_usage_color(colors, Some(89)), colors.amber);
        assert_eq!(super::composer_usage_color(colors, Some(90)), colors.red);
        assert_eq!(super::composer_usage_color(colors, None), colors.muted);

        assert_eq!(super::large_draft_est_tokens(11_999), None);
        assert_eq!(super::large_draft_est_tokens(12_000), Some(3_000));
        assert_eq!(super::large_draft_est_tokens(16_800), Some(4_200));
    }
}
