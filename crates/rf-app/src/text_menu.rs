//! The right-click menu of a text box (the address bar, a rename box, the search box, a dialog's field ...): Cut, Copy, Paste and
//! Select all, as the app's own menu in the app's language. The kit's own was Windows' plain menu in English only, which looked like
//! no menu of ours at all (issue 628: "I can't copy path with mouse but works with keyboard"; a Discord request for the rename box).

use std::ops::Range;

use gpui_kit::assets::IconName as L;
use gpui_kit::base::input::{InputBaseState, InputModeKind};
use gpui_kit::component::input::{Input, InputState, Paste, Textarea, TextareaState};
use gpui_kit::*;

use crate::fluent_menu::{Item, Menu, MenuIcon};
use crate::t;

/// `Input::new(state)` with our right-click menu instead of the kit's.
pub fn input(state: &Entity<InputState>) -> Input {
    let st = state.clone();
    Input::new(state).context_menu(move |nothing, window, cx| {
        show_mode(&st, window, cx);
        // (the kit shows nothing for an empty menu: ours is the one on the screen)
        nothing
    })
}

/// `Textarea::new(state)` with our right-click menu instead of the kit's.
pub fn textarea(state: &Entity<TextareaState>) -> Textarea {
    let st = state.clone();
    Textarea::new(state).context_menu(move |nothing, window, cx| {
        show_mode(&st, window, cx);
        nothing
    })
}

/// What the menu offers for a box: whether it can be changed, and whether it has a selection that may be copied.
fn offers(editable: bool, masked: bool, selected: bool) -> (bool, bool, bool) {
    let copy = selected && !masked;
    (copy && editable, copy, editable)
}

/// Safely slices `range` out of `text`, returning `None` if empty or off a UTF-8 char boundary.
pub(crate) fn selected_slice(text: &str, range: Range<usize>) -> Option<&str> {
    if range.start >= range.end || range.end > text.len() {
        return None;
    }
    if !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
        return None;
    }
    Some(&text[range])
}

/// Resolves the active selection range, falling back to `saved` (clamped to `text_len`) if focus
/// transfer or a popup transition transiently cleared the live selection.
pub(crate) fn effective_selection(live: Range<usize>, saved: Range<usize>, text_len: usize) -> Range<usize> {
    if live.start < live.end && live.end <= text_len {
        live
    } else {
        let start = saved.start.min(text_len);
        let end = saved.end.min(text_len);
        if start < end { start..end } else { live.start.min(text_len)..live.end.min(text_len) }
    }
}

/// Normalizes clipboard text for pasting into single-line vs multi-line inputs.
pub(crate) fn sanitize_paste_text(text: &str, multi_line: bool) -> String {
    if multi_line {
        return text.to_owned();
    }
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

fn show_mode<M: InputModeKind>(state: &Entity<InputBaseState<M>>, window: &mut Window, cx: &mut App) {
    show_at_mode(state, window.mouse_position(), window, cx);
}

pub(crate) fn show_at(state: &Entity<InputState>, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    show_at_mode(state, at, window, cx);
}

fn show_at_mode<M: InputModeKind>(state: &Entity<InputBaseState<M>>, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let (editable, masked, multi_line, saved_range, saved_reversed) = {
        let s = state.read(cx);
        let p = s.presentation();
        (p.is_editable(), p.is_masked(), p.is_multi_line(), s.selected_range(), s.is_selection_reversed())
    };
    let selected = !saved_range.is_empty();
    let (cut, copy, paste) = offers(editable, masked, selected);

    // Direct state-backed operations: deterministic whether triggered from the classic menu or
    // from the floating Radial HUD popup (never drops clipboard copy during focus transitions).
    let do_copy = {
        let st = state.clone();
        let saved = saved_range.clone();
        move |window: &mut Window, cx: &mut App| {
            let copied = st.update(cx, |s, cx| {
                s.focus(window, cx);
                let val = s.value();
                let live = s.selected_range();
                let range = effective_selection(live.clone(), saved.clone(), val.len());
                let out = selected_slice(&val, range.clone()).map(str::to_owned);
                if live.is_empty() && !range.is_empty() {
                    s.set_selected_range_with_direction(range, saved_reversed, cx);
                }
                out
            });
            if let Some(text) = copied {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
    };

    let do_cut = {
        let st = state.clone();
        let saved = saved_range.clone();
        move |window: &mut Window, cx: &mut App| {
            let cut_text = st.update(cx, |s, cx| {
                s.focus(window, cx);
                let val = s.value();
                let live = s.selected_range();
                let range = effective_selection(live.clone(), saved.clone(), val.len());
                let out = selected_slice(&val, range.clone()).map(str::to_owned);
                if out.is_some() {
                    if live.is_empty() {
                        s.set_selected_range_with_direction(range, saved_reversed, cx);
                    }
                    s.replace("", window, cx);
                }
                out
            });
            if let Some(text) = cut_text {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
    };

    let do_paste = {
        let st = state.clone();
        let saved = saved_range.clone();
        move |window: &mut Window, cx: &mut App| {
            let clip_text = cx.read_from_clipboard().and_then(|c| c.text());
            if let Some(raw) = clip_text {
                let text = sanitize_paste_text(&raw, multi_line);
                st.update(cx, |s, cx| {
                    s.focus(window, cx);
                    let len = s.value().len();
                    let live = s.selected_range();
                    let range = effective_selection(live.clone(), saved.clone(), len);
                    if live.is_empty() && !range.is_empty() {
                        s.set_selected_range_with_direction(range, saved_reversed, cx);
                    }
                    s.replace(text, window, cx);
                });
            } else {
                st.update(cx, |s, cx| s.focus(window, cx));
                window.dispatch_action(Box::new(Paste), cx);
            }
        }
    };

    let do_select_all = {
        let st = state.clone();
        move |window: &mut Window, cx: &mut App| {
            st.update(cx, |s, cx| {
                s.focus(window, cx);
                s.select_all(window, cx);
            });
        }
    };

    let items = vec![
        Item::action(t!("Kes"), MenuIcon::Lucide(L::Scissors), do_cut).hint("Ctrl+X").enabled(cut),
        Item::action(t!("Kopyala"), MenuIcon::Lucide(L::Copy), do_copy).hint("Ctrl+C").enabled(copy),
        Item::action(t!("Yapıştır"), MenuIcon::Lucide(L::ClipboardPaste), do_paste).hint("Ctrl+V").enabled(paste),
        Item::Separator,
        Item::action(t!("Tümünü seç"), MenuIcon::Lucide(L::SquareCheck), do_select_all).hint("Ctrl+A"),
    ];
    crate::fluent_menu::show(Menu { quick: Vec::new(), items }, at, window, cx);
}

#[cfg(test)]
mod tests {
    use super::{effective_selection, offers, sanitize_paste_text, selected_slice};

    #[core::prelude::v1::test]
    fn a_selection_is_cut_and_copied_where_the_box_allows_it() {
        assert_eq!(offers(true, false, true), (true, true, true));
        assert_eq!(offers(true, false, false), (false, false, true), "nothing selected: paste only");
        assert_eq!(offers(false, false, true), (false, true, false), "read-only: copy only");
        assert_eq!(offers(true, true, true), (false, false, true), "a hidden password is never copied out");
    }

    #[core::prelude::v1::test]
    fn selected_slice_handles_unicode_and_invalid_bounds() {
        let path = r"D:\PROYECTOS IA\Año\NEUTRO";
        assert_eq!(selected_slice(path, 0..path.len()), Some(path));
        assert_eq!(selected_slice(path, 3..15), Some("PROYECTOS IA"));
        assert_eq!(selected_slice(path, 5..5), None);
        assert_eq!(selected_slice(path, 0..999), None);
        // 'ñ' is 2 bytes at index 17..19: splitting inside it must return None instead of panicking.
        let n_idx = path.find('ñ').unwrap();
        assert_eq!(selected_slice(path, 0..(n_idx + 1)), None);
    }

    #[core::prelude::v1::test]
    fn effective_selection_falls_back_to_saved_when_live_cleared() {
        assert_eq!(effective_selection(2..8, 0..15, 20), 2..8);
        assert_eq!(effective_selection(15..15, 0..15, 20), 0..15);
        assert_eq!(effective_selection(0..0, 0..99, 10), 0..10);
    }

    #[core::prelude::v1::test]
    fn sanitize_paste_flattens_newlines_for_single_line_inputs() {
        assert_eq!(sanitize_paste_text("C:\\foo\r\nbar\nbaz", false), "C:\\foo bar baz");
        assert_eq!(sanitize_paste_text("line1\nline2", true), "line1\nline2");
    }
}
