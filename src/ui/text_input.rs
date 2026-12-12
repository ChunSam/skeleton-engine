use serde::{Deserialize, Serialize};

use crate::color::Color;
use crate::reflect::{Reflect, ReflectValue};

/// Text input widget component.
///
/// Attach to an entity together with `UiNode`.
/// `UiSystem` sets focus on click and updates the text by consuming the character buffer.
///
/// # Scene serialization note
/// `initial_text` holds the design-time starting content. A post-spawn hook in the scene
/// loader is responsible for copying `initial_text` → `text` after spawning from a scene
/// file. The runtime `text`, `cursor`, `focused`, `cursor_blink`, `cursor_visible`, and
/// `preedit` fields are not serialized.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TextInput {
    /// Design-time starting text. Copied to `text` by the post-spawn hook.
    pub initial_text: String,
    /// Runtime text buffer — not serialized.
    #[serde(skip)]
    pub text: String,
    /// UTF-8 byte index — not serialized.
    #[serde(skip)]
    pub cursor: usize,
    /// Whether the field is focused — not serialized.
    #[serde(skip)]
    pub focused: bool,
    pub placeholder: String,
    pub max_len: usize,
    /// Accumulated dt — not serialized.
    #[serde(skip)]
    pub cursor_blink: f32,
    /// Cursor blink visibility — not serialized.
    #[serde(skip)]
    pub cursor_visible: bool,
    /// IME preedit string — not serialized.
    #[serde(skip)]
    pub preedit: String,

    pub color_normal: Color,
    pub color_focused: Color,
    pub text_color: Color,
    pub font_size: f32,
}

impl Default for TextInput {
    fn default() -> Self {
        Self::new("")
    }
}

impl Reflect for TextInput {
    fn fields(&self) -> Vec<(&'static str, ReflectValue)> {
        vec![
            (
                "initial_text",
                ReflectValue::String(self.initial_text.clone()),
            ),
            (
                "placeholder",
                ReflectValue::String(self.placeholder.clone()),
            ),
            ("font_size", ReflectValue::F32(self.font_size)),
            ("max_len", ReflectValue::I32(self.max_len as i32)),
        ]
    }

    fn set_field(&mut self, name: &str, val: ReflectValue) -> bool {
        match (name, val) {
            ("initial_text", ReflectValue::String(v)) => {
                self.initial_text = v;
                true
            }
            ("placeholder", ReflectValue::String(v)) => {
                self.placeholder = v;
                true
            }
            ("font_size", ReflectValue::F32(v)) => {
                self.font_size = v;
                true
            }
            ("max_len", ReflectValue::I32(v)) => {
                self.max_len = v.max(0) as usize;
                true
            }
            _ => false,
        }
    }

    fn type_name(&self) -> &'static str {
        "TextInput"
    }
}

impl TextInput {
    pub fn new(placeholder: impl Into<String>) -> Self {
        Self {
            initial_text: String::new(),
            text: String::new(),
            cursor: 0,
            focused: false,
            placeholder: placeholder.into(),
            max_len: 256,
            cursor_blink: 0.0,
            cursor_visible: true,
            preedit: String::new(),
            color_normal: Color::rgba(0.424, 0.424, 0.485, 1.0),
            color_focused: Color::rgba(0.485, 0.537, 0.626, 1.0),
            text_color: Color::rgba_u8(220, 220, 220, 255),
            font_size: 16.0,
        }
    }

    pub fn with_max_len(mut self, n: usize) -> Self {
        self.max_len = n;
        self
    }

    pub fn with_font_size(mut self, size: f32) -> Self {
        self.font_size = size;
        self
    }

    pub fn current_color(&self) -> Color {
        if self.focused {
            self.color_focused
        } else {
            self.color_normal
        }
    }

    /// `cursor` clamped into `text` and snapped down to a char boundary.
    ///
    /// `text` and `cursor` are both public fields, so the entirely natural
    /// `input.text = loaded_name;` (or a shorter string arriving from a data table, a save, or
    /// a locale swap) leaves `cursor` pointing past the end — or into the middle of a
    /// multi-byte character. Every slicing read below then panics via `str::split_at` or
    /// `String::insert_str`, and it panics **inside the per-frame UI pass**, so the game dies on
    /// the next frame rather than at the assignment that caused it. Clamping at every site that
    /// uses `cursor` keeps the field public and forgiving instead of demanding callers remember a
    /// paired write.
    ///
    /// ⚠️ **Write sites need this as much as reads do, and that is what was missed.** Until
    /// v0.156.27 only `backspace` / `move_left` / `move_right` called it: `insert_char` and
    /// `delete_forward` indexed the raw `cursor`, so the very first keystroke into a field whose
    /// `text` had been assigned from code panicked in `String::insert` — and `delete_forward`
    /// panicked in `String::drain` for a cursor left mid-character, which its `>= len` guard
    /// cannot catch.
    fn safe_cursor(&self) -> usize {
        let mut c = self.cursor.min(self.text.len());
        while c > 0 && !self.text.is_char_boundary(c) {
            c -= 1;
        }
        c
    }

    /// Deletes the character immediately before the cursor (UTF-8 safe).
    pub fn backspace(&mut self) {
        self.cursor = self.safe_cursor();
        if self.cursor == 0 {
            return;
        }
        let mut char_start = self.cursor - 1;
        while !self.text.is_char_boundary(char_start) {
            char_start -= 1;
        }
        self.text.drain(char_start..self.cursor);
        self.cursor = char_start;
    }

    /// Moves the cursor one character boundary to the left (UTF-8 safe).
    pub fn move_left(&mut self) {
        self.cursor = self.safe_cursor();
        if self.cursor == 0 {
            return;
        }
        let mut i = self.cursor - 1;
        while !self.text.is_char_boundary(i) {
            i -= 1;
        }
        self.cursor = i;
    }

    /// Moves the cursor one character boundary to the right (UTF-8 safe).
    pub fn move_right(&mut self) {
        self.cursor = self.safe_cursor();
        if self.cursor >= self.text.len() {
            return;
        }
        let mut i = self.cursor + 1;
        while i < self.text.len() && !self.text.is_char_boundary(i) {
            i += 1;
        }
        self.cursor = i;
    }

    /// Moves the cursor to the beginning of the text.
    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    /// Moves the cursor to the end of the text.
    pub fn move_end(&mut self) {
        self.cursor = self.text.len();
    }

    /// Deletes the character at the cursor position (forward delete, UTF-8 safe).
    pub fn delete_forward(&mut self) {
        self.cursor = self.safe_cursor();
        if self.cursor >= self.text.len() {
            return;
        }
        let mut end = self.cursor + 1;
        while end < self.text.len() && !self.text.is_char_boundary(end) {
            end += 1;
        }
        self.text.drain(self.cursor..end);
    }

    /// Inserts a character at the cursor position.
    pub fn insert_char(&mut self, c: char) {
        self.cursor = self.safe_cursor();
        if self.text.len() + c.len_utf8() <= self.max_len {
            self.text.insert(self.cursor, c);
            self.cursor += c.len_utf8();
        }
    }

    pub fn insert_str(&mut self, s: &str) {
        for ch in s.chars() {
            self.insert_char(ch);
        }
    }

    pub fn text_with_preedit(&self) -> String {
        if self.preedit.is_empty() {
            return self.text.clone();
        }
        let mut out = self.text.clone();
        out.insert_str(self.safe_cursor(), &self.preedit);
        out
    }

    /// Builds the string the renderer shows: placeholder when empty and unfocused,
    /// otherwise the text with the IME preedit and a caret inserted at the real
    /// cursor position — not pinned to the end. `cursor` is always on a char boundary,
    /// so the splits are UTF-8 safe.
    ///
    /// While focused the caret slot is *always reserved* (a space when the blink is
    /// off, `|` when on), so blinking does not shift the trailing text back and forth.
    pub fn display_with_caret(&self, focused: bool, blink_on: bool) -> String {
        if self.text.is_empty() && self.preedit.is_empty() && !focused {
            return self.placeholder.clone();
        }
        let (head, tail) = self.text.split_at(self.safe_cursor());
        let caret = if !focused {
            ""
        } else if blink_on {
            "|"
        } else {
            " "
        };
        format!("{head}{}{caret}{tail}", self.preedit)
    }

    /// Remaining byte capacity before `max_len`. Zero means the field is full.
    pub fn remaining_capacity(&self) -> usize {
        self.max_len.saturating_sub(self.text.len())
    }

    /// Byte offset of the caret within the string from [`Self::display_with_caret`] —
    /// directly after the head text and the IME preedit. The renderer uses this to
    /// measure the caret's x for single-line horizontal scrolling.
    pub fn caret_display_offset(&self) -> usize {
        self.safe_cursor() + self.preedit.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigning_text_without_resetting_cursor_does_not_panic() {
        // `text` and `cursor` are both public fields, so this is the natural way to load a name
        // from a save, a data table, or a locale swap. The stale cursor then pointed past the
        // end and every slicing read panicked -- inside the per-frame UI pass, so the game died
        // a frame later, nowhere near this line.
        let mut input = TextInput::new("Enter name");
        input.text = "a very long previous value".to_string();
        input.cursor = input.text.len();
        input.text = "hi".to_string(); // cursor now way past the end

        assert_eq!(input.display_with_caret(true, true), "hi|");
        assert_eq!(input.text_with_preedit(), "hi");
        assert_eq!(input.caret_display_offset(), 2);
        input.backspace();
        assert_eq!(input.text, "h");
    }

    #[test]
    fn cursor_landing_mid_utf8_char_is_snapped_to_a_boundary() {
        let mut input = TextInput::new("");
        input.text = "한글".to_string();
        input.cursor = 1; // inside the first 3-byte char -- split_at would panic here
        assert_eq!(input.display_with_caret(true, true), "|한글");
    }

    #[test]
    fn insert_str_respects_utf8_max_len() {
        let mut input = TextInput::new("").with_max_len("한글".len());

        input.insert_str("한글!");

        assert_eq!(input.text, "한글");
    }

    #[test]
    fn cursor_movement_is_utf8_safe() {
        let mut input = TextInput::new("");
        input.insert_str("한a글"); // 3 + 1 + 3 bytes, cursor at end (7)
        assert_eq!(input.cursor, 7);

        input.move_left(); // before "글"
        assert_eq!(input.cursor, 4);
        input.move_left(); // before "a"
        assert_eq!(input.cursor, 3);
        input.move_home();
        assert_eq!(input.cursor, 0);

        input.move_right(); // past "한"
        assert_eq!(input.cursor, 3);
        input.delete_forward(); // removes "a"
        assert_eq!(input.text, "한글");
        assert_eq!(input.cursor, 3);

        input.move_end();
        assert_eq!(input.cursor, input.text.len());
        input.move_right(); // clamped at end
        assert_eq!(input.cursor, input.text.len());
    }

    #[test]
    fn display_with_caret_tracks_cursor() {
        let mut input = TextInput::new("type…");
        // Empty + unfocused → placeholder.
        assert_eq!(input.display_with_caret(false, false), "type…");

        input.focused = true;
        input.insert_str("한글"); // cursor at end (6 bytes)
        assert_eq!(input.display_with_caret(true, true), "한글|");
        // Blink off keeps a reserved space so the text does not shift.
        assert_eq!(input.display_with_caret(true, false), "한글 ");

        input.move_left(); // caret between 한 and 글
        assert_eq!(input.display_with_caret(true, true), "한|글");

        // Preedit composes at the caret, the bar sits after it.
        input.preedit = "ㄱ".to_string();
        assert_eq!(input.display_with_caret(true, true), "한ㄱ|글");
    }

    #[test]
    fn text_with_preedit_inserts_preview_at_cursor() {
        let mut input = TextInput::new("");
        input.insert_str("글");
        input.cursor = 0;
        input.preedit = "한".to_string();

        assert_eq!(input.text_with_preedit(), "한글");
        assert_eq!(input.text, "글");
    }

    #[test]
    fn remaining_capacity_tracks_max_len() {
        let mut input = TextInput::new("").with_max_len("한글".len()); // 6 bytes
        assert_eq!(input.remaining_capacity(), 6);
        input.insert_str("한"); // 3 bytes
        assert_eq!(input.remaining_capacity(), 3);
        input.insert_str("글"); // full
        assert_eq!(input.remaining_capacity(), 0);
        // Further input is rejected, capacity stays 0 (no underflow).
        input.insert_str("!");
        assert_eq!(input.remaining_capacity(), 0);
        assert_eq!(input.text, "한글");
    }

    #[test]
    fn caret_display_offset_accounts_for_preedit() {
        let mut input = TextInput::new("");
        input.insert_str("ab"); // cursor at 2
        assert_eq!(input.caret_display_offset(), 2);
        input.move_left(); // cursor at 1
        input.preedit = "ㄱ".to_string(); // 3 bytes inserted at cursor
                                          // display = "a" + "ㄱ" + caret + "b"; caret sits at byte 1 + 3 = 4.
        assert_eq!(input.caret_display_offset(), 1 + "ㄱ".len());
    }

    #[test]
    fn text_input_serde_roundtrip() {
        let mut ti = TextInput::new("Enter name");
        ti.initial_text = "Alice".to_string();
        ti.text = "runtime value".to_string(); // should NOT appear in RON
        let ron = ron::to_string(&ti).expect("serialize");
        // `text` (runtime) must not be in the serialized output.
        assert!(
            !ron.contains("runtime value"),
            "runtime text leaked into RON: {ron}"
        );
        // `initial_text` must be present.
        assert!(
            ron.contains("Alice"),
            "initial_text missing from RON: {ron}"
        );
        let back: TextInput = ron::from_str(&ron).expect("deserialize");
        assert_eq!(back.initial_text, "Alice");
        assert_eq!(back.placeholder, "Enter name");
        // Runtime fields default after deserialization.
        assert!(back.text.is_empty());
        assert!(!back.focused);
    }

    #[test]
    fn text_input_reflect_roundtrip() {
        let mut ti = TextInput::new("placeholder");
        assert!(ti.set_field("initial_text", ReflectValue::String("Hello".into())));
        assert_eq!(ti.initial_text, "Hello");
        assert!(ti.set_field("max_len", ReflectValue::I32(128)));
        assert_eq!(ti.max_len, 128);
        let fields = ti.fields();
        assert!(fields.iter().any(|(n, _)| *n == "placeholder"));
    }

    /// v0.156.27: `insert_char` indexed the raw `cursor`, so the first keystroke into a field
    /// whose `text` was reassigned from code panicked in `String::insert`. The sibling regression
    /// test `assigning_text_without_resetting_cursor_does_not_panic` builds this exact state but
    /// exercises only the read methods and `backspace`, so it never reached the write site.
    #[test]
    fn insert_char_survives_a_cursor_left_past_the_end() {
        let mut i = TextInput::new("");
        i.text = "a very long previous value".into();
        i.cursor = i.text.len();
        i.text = "hi".into(); // shorter text, stale cursor at 26
        i.insert_char('!');
        assert_eq!(i.text, "hi!");
        assert_eq!(i.cursor, 3);
    }

    /// v0.156.27: `delete_forward`'s `>= len` guard catches a past-the-end cursor but not one
    /// sitting mid-character, so `String::drain` panicked on the start bound.
    #[test]
    fn delete_forward_survives_a_cursor_mid_character() {
        let mut i = TextInput::new("");
        i.text = "한글".into();
        i.cursor = 1; // inside the 3-byte '한'
        i.delete_forward();
        assert_eq!(
            i.text, "글",
            "the cursor snaps back to 0 and deletes the whole character"
        );
    }
}
