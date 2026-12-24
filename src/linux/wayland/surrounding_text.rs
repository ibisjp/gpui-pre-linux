// Added by ibis inc. (not part of upstream gpui-pre-linux; Apache-2.0).
//
// Pure helpers for zwp_text_input_v3 surrounding text (issue #182, IME reconversion).
// The input method (fcitx5, IBus/Mozc) starts a reconversion from the text around the
// cursor and the selection, so the client has to send them with `set_surrounding_text`.
// The protocol counts UTF-8 bytes and limits the text to 4000 bytes; GPUI's InputHandler
// counts UTF-16 units. These functions convert between the two and cut the text, without
// depending on GPUI or wayland-client types so that they can be unit tested.
use std::ops::Range;

/// Protocol limit of `set_surrounding_text` (zwp_text_input_v3: "the maximum length is 4000 bytes").
pub(crate) const MAX_SURROUNDING_BYTES: usize = 4000;

/// How many UTF-16 units before and after the selection are asked of the InputHandler.
/// One UTF-16 unit is at least one UTF-8 byte, so this never asks for much more than the limit.
const CONTEXT_UTF16: usize = 1300;

/// The most UTF-16 units of the selection itself that are asked for (the rest cannot be sent anyway).
const MAX_SELECTION_UTF16: usize = 1300;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SurroundingText {
    pub text: String,
    /// Byte offset of the cursor (the moving end of the selection) in `text`.
    pub cursor: i32,
    /// Byte offset of the other end of the selection (equal to `cursor` without a selection).
    pub anchor: i32,
}

/// The UTF-16 range to ask the InputHandler for: the selection with some context on both sides.
pub(crate) fn query_range(selection: &Range<usize>) -> Range<usize> {
    let start = selection.start.saturating_sub(CONTEXT_UTF16);
    let selection_end = selection
        .end
        .min(selection.start.saturating_add(MAX_SELECTION_UTF16));
    start..selection_end.saturating_add(CONTEXT_UTF16)
}

fn utf16_to_byte(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= utf16 {
            return index;
        }
        units += ch.len_utf16();
    }
    text.len()
}

fn floor_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Builds the surrounding text to send.
///
/// `text` is the text the InputHandler returned and `text_start_utf16` is the document offset
/// (UTF-16) where it starts. `selection` is the document selection range (UTF-16) and `reversed`
/// tells that the cursor is at its start. Returns the text cut to 4000 bytes at character
/// boundaries around the cursor, with the cursor and the anchor as byte offsets in it.
pub(crate) fn build_surrounding_text(
    text: &str,
    text_start_utf16: usize,
    selection: &Range<usize>,
    reversed: bool,
) -> SurroundingText {
    let start_byte = utf16_to_byte(text, selection.start.saturating_sub(text_start_utf16));
    let end_byte = utf16_to_byte(text, selection.end.saturating_sub(text_start_utf16)).max(start_byte);
    let (cursor, anchor) = if reversed {
        (start_byte, end_byte)
    } else {
        (end_byte, start_byte)
    };

    let (window_start, window_end) = if text.len() <= MAX_SURROUNDING_BYTES {
        (0, text.len())
    } else {
        // Centre the window on the cursor; the cursor stays inside it.
        let window_start = ceil_boundary(text, cursor.saturating_sub(MAX_SURROUNDING_BYTES / 2));
        let window_end = floor_boundary(text, window_start + MAX_SURROUNDING_BYTES);
        (window_start, window_end)
    };
    let clamp = |offset: usize| offset.clamp(window_start, window_end) - window_start;
    SurroundingText {
        text: text[window_start..window_end].to_string(),
        cursor: clamp(cursor) as i32,
        anchor: clamp(anchor) as i32,
    }
}

/// Converts `delete_surrounding_text` (bytes before and after the cursor) to the UTF-16 range to
/// delete. `before` is the text before the cursor (ending at the cursor) and `after` the text after
/// it. A length that ends inside a character is shortened to the last whole character.
/// Returns `(utf16 units before, utf16 units after)`.
pub(crate) fn delete_lengths_utf16(
    before: &str,
    after: &str,
    before_bytes: u32,
    after_bytes: u32,
) -> (usize, usize) {
    let before_bytes = (before_bytes as usize).min(before.len());
    let from = ceil_boundary(before, before.len() - before_bytes);
    let before_units = before[from..].encode_utf16().count();
    let after_bytes = (after_bytes as usize).min(after.len());
    let to = floor_boundary(after, after_bytes);
    let after_units = after[..to].encode_utf16().count();
    (before_units, after_units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_sent_whole_with_byte_offsets() {
        // "あい" = 6 bytes; "あいう" with the selection on "い" (UTF-16 1..2).
        let s = build_surrounding_text("あいう", 0, &(1..2), false);
        assert_eq!(s.text, "あいう");
        assert_eq!((s.cursor, s.anchor), (6, 3));
        let s = build_surrounding_text("あいう", 0, &(1..2), true);
        assert_eq!((s.cursor, s.anchor), (3, 6));
    }

    #[test]
    fn surrogate_pairs_count_two_utf16_units() {
        // U+20BB7 is two UTF-16 units and four UTF-8 bytes.
        let s = build_surrounding_text("a𠮷b", 0, &(3..3), false);
        assert_eq!((s.cursor, s.anchor), (5, 5));
        let s = build_surrounding_text("a𠮷b", 0, &(1..3), false);
        assert_eq!((s.cursor, s.anchor), (5, 1));
    }

    #[test]
    fn text_start_offset_is_subtracted() {
        let s = build_surrounding_text("いう", 1, &(2..3), false);
        assert_eq!((s.cursor, s.anchor), (6, 3));
    }

    #[test]
    fn long_text_is_cut_to_4000_bytes_at_char_boundaries() {
        let text = "あ".repeat(3000); // 9000 bytes
        let s = build_surrounding_text(&text, 0, &(1500..1500), false);
        assert!(s.text.len() <= MAX_SURROUNDING_BYTES);
        assert!(s.text.len() > MAX_SURROUNDING_BYTES - 3);
        assert_eq!(s.cursor, s.anchor);
        assert!(s.text.is_char_boundary(s.cursor as usize));
        // The cursor is near the middle of the window.
        assert!((s.cursor - 2000).abs() <= 3);
    }

    #[test]
    fn cursor_at_start_and_end_of_long_text_stays_inside() {
        let text = "x".repeat(10_000);
        let s = build_surrounding_text(&text, 0, &(0..0), false);
        assert_eq!((s.text.len(), s.cursor), (4000, 0));
        let s = build_surrounding_text(&text, 0, &(10_000..10_000), false);
        assert_eq!((s.text.len(), s.cursor), (2000, 2000));
    }

    #[test]
    fn selection_longer_than_the_window_is_clamped() {
        let text = "x".repeat(10_000);
        let s = build_surrounding_text(&text, 0, &(1000..9000), false);
        // Cursor at 9000: window 7000..11000 -> 7000..10000.
        assert_eq!(s.cursor as usize, 2000);
        assert_eq!(s.anchor, 0);
        assert!(s.cursor as usize <= s.text.len());
    }

    #[test]
    fn query_range_adds_context_and_caps_the_selection() {
        assert_eq!(query_range(&(10..20)), 0..1320);
        assert_eq!(query_range(&(5000..5010)), 3700..6310);
        assert_eq!(query_range(&(0..100_000)), 0..2600);
    }

    #[test]
    fn delete_lengths_convert_bytes_to_utf16() {
        // Before the cursor: "aあ" (4 bytes, 2 units); after: "い𠮷" (7 bytes, 3 units).
        assert_eq!(delete_lengths_utf16("aあ", "い𠮷", 3, 3), (1, 1));
        assert_eq!(delete_lengths_utf16("aあ", "い𠮷", 4, 7), (2, 3));
        // A length ending inside a character is shortened: 2 bytes before covers no whole character.
        assert_eq!(delete_lengths_utf16("aあ", "い𠮷", 2, 2), (0, 0));
        // Longer than the text.
        assert_eq!(delete_lengths_utf16("a", "b", 10, 10), (1, 1));
    }
}
